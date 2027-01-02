"""Comprehensive unit tests for the strfence Python bindings."""

import array
import ast
import codecs
import collections
import contextlib
import ctypes
import enum
import gc
import inspect
import io
import itertools
from pathlib import Path
import pickle
import subprocess
import sys
import sysconfig
import threading
import time
import unittest
import weakref

import strfence
import strfence.csv
import strfence.cstr
import strfence.hygiene
import strfence.io
import strfence.json
import strfence.markdown
import strfence.preview
import strfence.url
import strfence.utf16
import strfence.writer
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
        for malformed in (b"\xff", bytearray(b"\xff"), memoryview(b"\xff")):
            with self.assertRaises(strfence.ZeroLimitError):
                strfence.chunk(malformed, 0)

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


class TestSubclassInputs(unittest.TestCase):
    """A `str` or `bytes` subclass instance is read as the text it holds and never kept."""

    class Text(str):
        pass

    class Data(bytes):
        pass

    def test_text_is_a_plain_str_whether_or_not_it_was_cut(self):
        class Color(str, enum.Enum):
            RED = "red"  # formats as "Color.RED", which no budget of 3 bytes allows

        long = "x" * 9000  # `bytes` prefixes above 4096 bytes are kept by reference
        for data, plain in (
            (Color.RED, "red"),
            (self.Text("red"), "red"),
            (self.Data(b"red"), b"red"),
            (self.Text(""), ""),
            (self.Data(b""), b""),
            (self.Text(long), long),
            (self.Data(long.encode("utf-8")), long),
        ):
            for cap in (0, 2, 3, 5000, 9000):
                for clamp in (
                    strfence.truncate,
                    strfence.json.clamp_json,
                    strfence.markdown.clamp_markdown,
                    strfence.cstr.clamp_until_nul_plan,
                ):
                    with self.subTest(type=type(data).__name__, cap=cap, clamp=clamp.__name__):
                        res = clamp(data, cap)
                        self.assertIs(type(res.text), str)
                        self.assertEqual(res, clamp(plain, cap))
            for output in ("str", "bytes"):
                self.assertEqual(
                    list(strfence.chunk(data, 4, output=output)),
                    list(strfence.chunk(plain, 4, output=output)),
                )
            for limit in (4, 9000):
                chunks = list(strfence.markdown.chunk_markdown(data, limit))
                self.assertEqual(chunks, list(strfence.markdown.chunk_markdown(plain, limit)))
                self.assertLessEqual({type(c.text) for c in chunks} | {type(c.body) for c in chunks}, {str})

    def test_an_input_that_owns_its_result_is_collected(self):
        class Marker:
            """Stands in for its owner: a `bytes` subclass instance has no weak references."""

        for make in (self.Text, lambda text: self.Data(text.encode("utf-8"))):
            for attach in (
                lambda owner: strfence.truncate(owner, 9000),
                lambda owner: strfence.truncate(owner, 5000),
                lambda owner: strfence.chunk(owner, 4),
                lambda owner: strfence.chunk(owner, 4, output="bytes"),
                lambda owner: strfence.markdown.clamp_markdown(owner, 9000),
                lambda owner: strfence.markdown.chunk_markdown(owner, 4),
                lambda owner: next(strfence.markdown.chunk_markdown(owner, 9000)),
            ):
                refs = []
                for _ in range(20):
                    owner = make("x" * 9000)
                    owner.marker = Marker()
                    owner.kept = attach(owner)
                    refs.append(weakref.ref(owner.marker))
                    del owner
                    gc.collect()
                self.assertEqual([ref() for ref in refs if ref() is not None], [])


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
            lambda s: strfence.markdown.clamp_markdown(s, 4),
            lambda s: strfence.markdown.chunk_markdown(s, 4),
            lambda s: strfence.cstr.clamp_until_nul(s, 4),
            lambda s: strfence.cstr.clamp_until_nul_plan(s, 4),
            lambda s: strfence.cstr.clamp_until_nul_for_suffix(s, 4, 1),
            lambda s: strfence.cstr.clamp_nul_sanitized(s, 4),
            lambda s: strfence.cstr.clamp_nul_sanitized_for_suffix(s, 4, 1),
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

        # The README's way to lend a `ctypes` array, which is not accepted as it is.
        c_buf = ctypes.create_string_buffer(16)
        strfence.cstr.write_cstr_prefix(memoryview(c_buf).cast("B"), "hi")
        self.assertEqual(c_buf.value, b"hi")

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

        # Every byte-stream class rejects `str`; the one-shot functions and writers accept it.
        for name, feed in (
            ("StreamClamper", strfence.StreamClamper(4).push),
            ("Utf8StreamValidator", strfence.Utf8StreamValidator().push),
            ("StreamChunker", strfence.StreamChunker(4).push),
            ("ChunkWriter", strfence.ChunkWriter(io.BytesIO(), 4).write),
        ):
            with self.subTest(cls=name), self.assertRaisesRegex(TypeError, "bytes-like object is required"):
                feed("abc")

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

    def test_stream_clamper_with_suffix(self):
        data = "aé€🦀zé!".encode("utf-8")
        for suffix in ("", "…", "...", "🦀.", "x" * 20):
            suffix_len = len(suffix.encode("utf-8"))
            for max_bytes in range(len(data) + 3):
                for step in (1, 3, len(data)):
                    with self.subTest(suffix=suffix, max_bytes=max_bytes, step=step):
                        clamper = strfence.StreamClamper(max_bytes, suffix=suffix)
                        self.assertEqual(clamper.suffix, suffix)
                        for start in range(0, len(data), step):
                            clamper.push(data[start : start + step])
                        res = clamper.finish()
                        # Room is given up only on truncation, and then even to a suffix that
                        # does not fit at all.
                        truncated = len(data) > max_bytes
                        room = max(max_bytes - suffix_len, 0) if truncated else max_bytes
                        retained = strfence.truncate(data, room)
                        applied = truncated and 0 < suffix_len <= max_bytes
                        self.assertEqual(res.text, retained.text + (suffix if applied else ""))
                        self.assertLessEqual(len(res.text.encode("utf-8")), max_bytes)
                        self.assertEqual(
                            (res.end, res.original_len, res.was_truncated, res.dropped_bytes, res.suffix_applied),
                            (retained.end, len(data), truncated, len(data) - retained.end, applied),
                        )
                        # `slice` returns the retained input, never the suffix.
                        self.assertEqual(bytes(res.slice(data)), retained.text.encode("utf-8"))

        res = strfence.StreamClamper(8, "...")
        res.push(b"hello world")
        res = res.finish()
        self.assertEqual(
            repr(res), "ClampResult(end=5, original_len=11, was_truncated=True, suffix_applied=True)"
        )
        self.assertEqual(
            repr(strfence.truncate("hello", 5)),
            "ClampResult(end=5, original_len=5, was_truncated=False, suffix_applied=False)",
        )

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

    def test_preview_max_lines_for_suffix(self):
        clamp = strfence.preview.clamp_max_lines_for_suffix
        text = "one\ntwo\nthree"
        for data in (text, text.encode("utf-8"), bytearray(text, "utf-8")):
            with self.subTest(data=type(data).__name__):
                # Nothing is reserved while the input fits both caps.
                whole = clamp(data, 3, 13, 3)
                self.assertEqual((whole.text, whole.was_truncated), (text, False))
                # Either cap reserves room for the suffix, which does not count as a line.
                by_lines = clamp(data, 2, 100, 3)
                self.assertEqual((by_lines.text, by_lines.was_truncated), ("one\ntwo", True))
                by_bytes = clamp(data, 3, 9, 3)
                self.assertEqual((by_bytes.text, by_bytes.dropped_bytes), ("one", 10))
                self.assertFalse(by_bytes.suffix_applied)  # the caller appends it
                self.assertEqual(clamp(data, 2, 5, 6).text, "")
        with self.assertRaises(strfence.StrfenceUtf8Error) as ctx:
            clamp(b"ab\n\xff", 1, 1, 1)
        self.assertEqual((ctx.exception.valid_up_to, ctx.exception.error_len), (3, 1))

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

        # Byte input validates the whole slice (`Utf8Error` parity with `bytes.decode`) while
        # the NUL is searched only within `max_bytes`: a bad byte beyond the cap still raises.
        res = strfence.cstr.clamp_until_nul(b"a\x00bc", 4)
        self.assertEqual((res.text, res.end, res.original_len, res.was_truncated), ("a", 1, 4, True))
        with self.assertRaises(strfence.StrfenceUtf8Error) as ctx:
            strfence.cstr.clamp_until_nul(b"a\x00b\xff", 4)
        self.assertEqual((ctx.exception.valid_up_to, ctx.exception.error_len), (3, 1))
        with self.assertRaises(strfence.StrfenceUtf8Error) as ctx:
            strfence.cstr.clamp_until_nul(b"a\x00b\xc3", 4)
        self.assertEqual((ctx.exception.valid_up_to, ctx.exception.error_len), (3, None))
        with self.assertRaises(strfence.StrfenceUtf8Error) as ctx:
            strfence.cstr.clamp_until_nul(b"a\x00b\xff", 2)
        self.assertEqual((ctx.exception.valid_up_to, ctx.exception.error_len), (3, 1))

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

    def test_cstr_nul_sanitized_clamping(self):
        # Parity with src/cstr.rs & bindings/c (StrfenceNulSanitizedPlan)
        for payload in (
            "a\x00b",
            b"a\x00b",
            bytearray(b"a\x00b"),
            memoryview(b"__a\x00b__")[2:5],
            array.array("B", b"a\x00b"),
        ):
            res = strfence.cstr.clamp_nul_sanitized(payload, 4)
            self.assertIsInstance(res, strfence.NulSanitizedClampResult)
            self.assertEqual(res.text, "a\x00")
            self.assertEqual(res.end, 2)
            self.assertEqual(res.sanitized_len, 4)
            self.assertTrue(res.had_nul)
            self.assertEqual(res.original_len, 3)
            self.assertTrue(res.was_truncated)
            self.assertEqual(res.dropped_bytes, 1)
            self.assertNotIn("a\x00", repr(res))

            if not isinstance(payload, str):
                self.assertEqual(bytes(res.slice(payload)), b"a\x00")

        # Byte-boundary cliff when \x00 expands to 3-byte U+FFFD
        cliff = strfence.cstr.clamp_nul_sanitized("a\x00b", 3)
        self.assertEqual(cliff.text, "a")
        self.assertEqual(cliff.end, 1)
        self.assertEqual(cliff.sanitized_len, 1)
        self.assertFalse(cliff.had_nul)
        self.assertTrue(cliff.was_truncated)
        self.assertEqual(cliff.dropped_bytes, 2)

        self.assertEqual(strfence.cstr.clamp_nul_sanitized("\x00", 2).text, "")
        fit_nul = strfence.cstr.clamp_nul_sanitized("\x00", 3)
        self.assertEqual(fit_nul.text, "\x00")
        self.assertEqual(fit_nul.sanitized_len, 3)
        self.assertTrue(fit_nul.had_nul)
        self.assertFalse(fit_nul.was_truncated)

        # Invariants across caps and parity with write_nul_sanitized
        sample = "a\x00é\x00🦀"
        sample_bytes = sample.encode("utf-8")
        full_sanitized_len = len(sample.replace("\x00", "\ufffd").encode("utf-8"))
        for cap in range(full_sanitized_len + 3):
            plan = strfence.cstr.clamp_nul_sanitized(sample, cap)
            bplan = strfence.cstr.clamp_nul_sanitized(sample_bytes, cap)
            self.assertEqual(plan, bplan)
            rendered = plan.text.replace("\x00", "\ufffd").encode("utf-8")
            self.assertEqual(len(rendered), plan.sanitized_len)
            self.assertLessEqual(plan.sanitized_len, cap)
            self.assertEqual(plan.had_nul, "\x00" in plan.text)
            self.assertEqual(plan.end, len(plan.text.encode("utf-8")))
            self.assertEqual(plan.original_len, len(sample_bytes))
            self.assertEqual(plan.was_truncated, plan.end < plan.original_len)
            self.assertEqual(plan.dropped_bytes, plan.original_len - plan.end)

            dst = bytearray(cap)
            written = strfence.cstr.write_nul_sanitized(dst, sample, False)
            self.assertEqual(bytes(written.slice(dst)), rendered)
            self.assertEqual(written.raw_prefix_len, plan.end)
            self.assertEqual(written.had_nul, plan.had_nul)

        # Suffix reservation parity
        no_trunc = strfence.cstr.clamp_nul_sanitized_for_suffix("a\x00b", 8, 3)
        self.assertEqual(no_trunc.text, "a\x00b")
        self.assertEqual(no_trunc.sanitized_len, 5)
        self.assertTrue(no_trunc.had_nul)
        self.assertFalse(no_trunc.was_truncated)

        for payload in ("a\x00bc", b"a\x00bc", bytearray(b"a\x00bc"), memoryview(b"a\x00bc")):
            suf = strfence.cstr.clamp_nul_sanitized_for_suffix(payload, 5, 1)
            self.assertEqual(suf.text, "a\x00")
            self.assertEqual(suf.end, 2)
            self.assertEqual(suf.sanitized_len, 4)
            self.assertTrue(suf.had_nul)
            self.assertTrue(suf.was_truncated)
            self.assertEqual(suf.dropped_bytes, 2)

        over_suffix = strfence.cstr.clamp_nul_sanitized_for_suffix("a\x00bc", 2, 10)
        self.assertEqual(over_suffix.text, "")
        self.assertEqual(over_suffix.end, 0)
        self.assertEqual(over_suffix.sanitized_len, 0)
        self.assertFalse(over_suffix.had_nul)
        self.assertTrue(over_suffix.was_truncated)
        self.assertEqual(over_suffix.dropped_bytes, 4)

        # __eq__ and large zero-copy bytes path
        r1 = strfence.cstr.clamp_nul_sanitized("a\x00b", 4)
        r2 = strfence.cstr.clamp_nul_sanitized(b"a\x00b", 4)
        r3 = strfence.cstr.clamp_nul_sanitized("a\x00b", 3)
        self.assertEqual(r1, r2)
        self.assertNotEqual(r1, r3)
        self.assertNotEqual(r1, "a\x00")

        big = b"x" * 5000 + b"\x00tail"
        big_res = strfence.cstr.clamp_nul_sanitized(big, 5003)
        self.assertEqual(big_res.end, 5001)
        self.assertEqual(big_res.sanitized_len, 5003)
        self.assertTrue(big_res.had_nul)
        self.assertEqual(len(big_res.text), 5001)
        self.assertEqual(bytes(big_res.slice(big)), b"x" * 5000 + b"\x00")

        # Strict full-slice UTF-8 errors (even past max_bytes or after NUL)
        for bad, exp_up_to, exp_len in (
            (b"a\x00b\xff", 3, 1),
            (b"ok\xc3", 2, None),
        ):
            for fn in (
                lambda b: strfence.cstr.clamp_nul_sanitized(b, 2),
                lambda b: strfence.cstr.clamp_nul_sanitized_for_suffix(b, 2, 1),
                lambda b: strfence.cstr.clamp_until_nul_plan(b, 2),
                lambda b: strfence.cstr.clamp_until_nul_for_suffix(b, 2, 1),
            ):
                with self.assertRaises(strfence.StrfenceUtf8Error) as ctx:
                    fn(bad)
                self.assertEqual(ctx.exception.valid_up_to, exp_up_to)
                self.assertEqual(ctx.exception.error_len, exp_len)

    def test_cstr_until_nul_plan_reports_the_stop_reason(self):
        # Parity with src/cstr.rs `UntilNulPlan`: the same text can end at a `\0` or at the cap.
        plan = strfence.cstr.clamp_until_nul_plan("ab\x00c", 10)
        self.assertIsInstance(plan, strfence.UntilNulPlan)
        self.assertEqual(plan.text, "ab")
        self.assertEqual((plan.end, plan.original_len, plan.dropped_bytes), (2, 4, 2))
        self.assertTrue(plan.was_truncated)
        self.assertTrue(plan.stopped_at_nul)
        capped = strfence.cstr.clamp_until_nul_plan("abcdef", 2)
        self.assertEqual(capped.text, "ab")
        self.assertFalse(capped.stopped_at_nul)
        self.assertNotEqual(plan, capped)
        # A `\0` exactly at the cap counts as a NUL stop; the end of the input does not.
        self.assertTrue(strfence.cstr.clamp_until_nul_plan("ab\x00c", 2).stopped_at_nul)
        self.assertFalse(strfence.cstr.clamp_until_nul_plan("abc", 2).stopped_at_nul)
        whole = strfence.cstr.clamp_until_nul_plan("abc", 10)
        self.assertEqual((whole.text, whole.was_truncated, whole.stopped_at_nul), ("abc", False, False))
        self.assertNotIn("ab", repr(plan))

        # The `str` and byte paths agree for every input kind.
        sample = "a\x00é\x00🦀"
        for cap in range(len(sample.encode("utf-8")) + 3):
            str_plan = strfence.cstr.clamp_until_nul_plan(sample, cap)
            self.assertEqual(
                str_plan,
                strfence.cstr.clamp_until_nul_plan(bytearray(sample.encode("utf-8")), cap),
            )
            self.assertEqual(str_plan, strfence.cstr.clamp_until_nul_plan(sample.encode("utf-8"), cap))
            self.assertEqual(str_plan.text, strfence.cstr.clamp_until_nul(sample, cap).text)
            self.assertEqual(
                str_plan.stopped_at_nul,
                sample.encode("utf-8")[str_plan.end : str_plan.end + 1] == b"\x00",
            )
            self.assertEqual(str_plan.was_truncated, str_plan.end < str_plan.original_len)
            self.assertEqual(str_plan.dropped_bytes, str_plan.original_len - str_plan.end)
        big = b"x" * 5000 + b"\x00tail"
        big_plan = strfence.cstr.clamp_until_nul_plan(big, 5003)
        self.assertEqual((big_plan.end, big_plan.stopped_at_nul), (5000, True))
        self.assertEqual(bytes(big_plan.slice(big)), b"x" * 5000)

        # Suffix reservation follows a capacity stop only, in `str` and bytes alike.
        cap_stop = strfence.cstr.clamp_until_nul_for_suffix("abcdefghij", 8, 3)
        self.assertEqual((cap_stop.text, cap_stop.end), ("abcde", 5))
        self.assertTrue(cap_stop.was_truncated)
        self.assertFalse(cap_stop.stopped_at_nul)
        self.assertEqual(cap_stop.end + 3, 8)
        self.assertEqual(cap_stop, strfence.cstr.clamp_until_nul_for_suffix(b"abcdefghij", 8, 3))
        nul_stop = strfence.cstr.clamp_until_nul_for_suffix("abcdef\x00gh", 8, 3)
        self.assertEqual((nul_stop.text, nul_stop.stopped_at_nul), ("abcdef", True))
        self.assertEqual(nul_stop, strfence.cstr.clamp_until_nul_plan("abcdef\x00gh", 8))
        self.assertEqual(strfence.cstr.clamp_until_nul_for_suffix("ab\x00c", 2, 3).text, "ab")
        self.assertEqual(
            strfence.cstr.clamp_until_nul_for_suffix("abcdef", 8, 3),
            strfence.cstr.clamp_until_nul_plan("abcdef", 8),
        )
        self.assertEqual(strfence.cstr.clamp_until_nul_for_suffix("abcdef", 8, 0), strfence.cstr.clamp_until_nul_plan("abcdef", 8))
        for suffix_bytes in (0, 1, 2, 3, 4, 10, 2**64 - 1):
            for cap in range(12):
                for payload in (sample, sample.encode("utf-8")):
                    plan = strfence.cstr.clamp_until_nul_for_suffix(payload, cap, suffix_bytes)
                    plain = strfence.cstr.clamp_until_nul_plan(payload, cap)
                    self.assertEqual(plan.stopped_at_nul, plain.stopped_at_nul)
                    self.assertLessEqual(plan.end, plain.end)
                    if plain.stopped_at_nul or not plain.was_truncated or suffix_bytes == 0:
                        self.assertEqual(plan, plain)
                    elif suffix_bytes <= cap:
                        self.assertEqual(plan.end + suffix_bytes <= cap, True)
                    else:
                        self.assertEqual(plan.text, "")
        # Strict full-slice UTF-8 errors, even past the cap.
        with self.assertRaises(strfence.StrfenceUtf8Error) as ctx:
            strfence.cstr.clamp_until_nul_plan(b"ok\xff", 1)
        self.assertEqual((ctx.exception.valid_up_to, ctx.exception.error_len), (2, 1))
        with self.assertRaises(strfence.StrfenceUtf8Error) as ctx:
            strfence.cstr.clamp_until_nul_for_suffix(b"ok\xff", 1, 3)
        self.assertEqual((ctx.exception.valid_up_to, ctx.exception.error_len), (2, 1))

    def test_cstr_write_cstr_prefix_for_suffix(self):
        dst = bytearray(5)
        w = strfence.cstr.write_cstr_prefix_for_suffix(dst, "abcdef", "...")
        self.assertEqual(
            (w.written_bytes, w.retained_prefix_bytes, w.end, w.original_len, w.dropped_bytes),
            (4, 1, 1, 6, 5),
        )
        self.assertTrue(w.was_truncated)
        self.assertTrue(w.suffix_applied)
        self.assertFalse(w.truncated_at_nul)
        self.assertTrue(w.nul_terminated)
        self.assertEqual(bytes(w.slice(dst)), b"a...")
        self.assertEqual(bytes(dst), b"a...\x00")

        # The payload cap is `len(dst) - 1`; a 4-byte scalar is never split.
        dst = bytearray(b"\xaa" * 5)
        w = strfence.cstr.write_cstr_prefix_for_suffix(dst, "a\U0001f980b", "...")
        self.assertEqual((bytes(dst), w.written_bytes, w.retained_prefix_bytes), (b"a...\x00", 4, 1))
        # A 5-byte suffix cannot fit the 4-byte cap: only the NUL is written.
        dst = bytearray(b"\xaa" * 5)
        w = strfence.cstr.write_cstr_prefix_for_suffix(dst, "abcdef", ".....")
        self.assertEqual((bytes(dst), w.written_bytes, w.suffix_applied, w.nul_terminated), (b"\x00" + b"\xaa" * 4, 0, False, True))
        # A 4-byte suffix fills the cap: "...." + NUL with an empty prefix.
        dst = bytearray(b"\xaa" * 5)
        w = strfence.cstr.write_cstr_prefix_for_suffix(dst, "abcdef", "....")
        self.assertEqual((bytes(dst), w.written_bytes, w.retained_prefix_bytes, w.suffix_applied), (b"....\x00", 4, 0, True))
        self.assertEqual(w.dropped_bytes, 6)
        # dst_len 1 -> only the NUL; dst_len 0 -> nothing written.
        one = bytearray(b"\x55")
        w = strfence.cstr.write_cstr_prefix_for_suffix(one, "abcdef", "...")
        self.assertEqual((bytes(one), w.written_bytes, w.nul_terminated, w.suffix_applied), (b"\x00", 0, True, False))
        empty = bytearray(0)
        w = strfence.cstr.write_cstr_prefix_for_suffix(empty, "abcdef", "...")
        self.assertEqual((w.written_bytes, w.nul_terminated, w.suffix_applied, w.was_truncated), (0, False, False, True))
        # An interior `\0` stop keeps the complete NUL-fenced string and never gains a suffix.
        dst = bytearray(8)
        w = strfence.cstr.write_cstr_prefix_for_suffix(dst, "ab\x00cd", "...")
        self.assertEqual((bytes(dst[:3]), w.written_bytes, w.truncated_at_nul, w.suffix_applied), (b"ab\x00", 2, True, False))
        self.assertEqual((w.end, w.dropped_bytes), (2, 3))
        # "abcdef\x00gh" into 5 bytes: the cap stops the prefix before the `\0` is reached.
        dst = bytearray(b"\xaa" * 5)
        w = strfence.cstr.write_cstr_prefix_for_suffix(dst, "abcdef\x00gh", "...")
        self.assertEqual((bytes(dst), w.retained_prefix_bytes, w.dropped_bytes, w.suffix_applied), (b"a...\x00", 1, 8, True))
        # Fits exactly: unchanged, no suffix.
        dst = bytearray(6)
        w = strfence.cstr.write_cstr_prefix_for_suffix(dst, "caf\xe9", "...")
        self.assertEqual((bytes(dst[:6]), w.suffix_applied, w.was_truncated), (b"caf\xc3\xa9\x00", False, False))
        # An empty suffix equals `write_cstr_prefix`; byte input behaves like `str`.
        a, b = bytearray(b"\xee" * 5), bytearray(b"\xee" * 5)
        plain = strfence.cstr.write_cstr_prefix(a, "caf\xe9")
        w = strfence.cstr.write_cstr_prefix_for_suffix(b, b"caf\xc3\xa9", "")
        self.assertEqual((w, bytes(b)), (plain, bytes(a)))
        w = strfence.cstr.write_cstr_prefix_for_suffix(b, b"caf\xc3\xa9")
        self.assertEqual((w, bytes(b)), (plain, bytes(a)))
        self.assertEqual(w.end, 3)
        # Equality covers the suffix flag and the retained count.
        self.assertNotEqual(plain, strfence.cstr.write_cstr_prefix_for_suffix(bytearray(5), b"caf\xc3\xa9", "..."))
        # A suffix containing NUL is refused before anything is written.
        dst = bytearray(b"\xaa" * 8)
        with self.assertRaises(ValueError):
            strfence.cstr.write_cstr_prefix_for_suffix(dst, "abc", ".\x00.")
        self.assertEqual(bytes(dst), b"\xaa" * 8)
        self.assertNotIn("abcdef", repr(w))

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

        # An exact in-place truncation matches a separate destination at every length, also
        # where a multibyte scalar straddles the end of `dst`.
        cstr = strfence.cstr
        writers = (
            ("write_json_into", strfence.json.write_json_into),
            ("write_csv_into", strfence.csv.write_csv_into),
            ("write_url_into", strfence.url.write_url_into),
            ("write_xml_into", strfence.xml.write_xml_into),
            ("write_cstr_prefix", cstr.write_cstr_prefix),
            ("write_cstr_prefix_for_suffix", lambda dst, src: cstr.write_cstr_prefix_for_suffix(dst, src, ".")),
            ("write_nul_sanitized", cstr.write_nul_sanitized),
            ("write_nul_sanitized unterminated", lambda dst, src: cstr.write_nul_sanitized(dst, src, False)),
        )
        for text in ("abcdé and more", "€uro,\"x\" & 🦀", "a\x00é\n🦀🦀b"):
            raw = text.encode("utf-8")
            for name, write in writers:
                for dst_len in range(len(raw) + 1):
                    with self.subTest(writer=name, text=text, dst_len=dst_len):
                        separate = bytearray(raw[:dst_len])
                        expected = write(separate, raw)
                        shared = bytearray(raw)
                        result = write(memoryview(shared)[:dst_len], shared)
                        self.assertEqual((result, shared[:dst_len]), (expected, separate))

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


class TestMarkdown(unittest.TestCase):
    """The core chooses the breaks; only outputs that leave it no choice are written out here."""

    CODE = "```sh\none\ntwo\nthree\n```\n"
    DOCUMENT = (
        "```py\né = 1\nprint(é)\nprint(é)\n```\n\n"  # first, so that small budgets have to cut it
        "# Títle\r\n\r\nSome *text* that is long enough to be cut, and a 🦀.\r\n\r\n"
        "1. item\n\n   ~~~~\n   one\n   two\n   three\n   ~~~~\n\n"
        "> quote\n>\n> ```\n> x\n> y\n> z\n> ```\n\n"
        "<!-- comment -->\n\n    indented\n\nlast line without an end"
    )

    @staticmethod
    def _inputs(text):
        raw = text.encode("utf-8")
        return (
            text,
            raw,
            bytearray(raw),
            memoryview(raw),
            memoryview(bytearray(raw)).toreadonly(),
            array.array("B", raw),
        )

    def _smallest_limit(self, text):
        """Follows each error to the limit it asks for."""
        limit = 1
        while True:
            try:
                strfence.markdown.chunk_markdown(text, limit)
                return limit
            except strfence.LimitTooSmallError as exc:
                self.assertEqual(exc.limit, limit)
                self.assertGreater(exc.required, limit)
                limit = exc.required

    def test_clamp_closes_the_fence_it_cuts(self):
        raw = self.CODE.encode("utf-8")
        for data in self._inputs(self.CODE):
            with self.subTest(data=type(data).__name__):
                res = strfence.markdown.clamp_markdown(data, 17)
                self.assertEqual(res.text, "```sh\none\ntwo\n```")
                self.assertEqual(str(res), res.text)
                self.assertEqual(res.body, "```sh\none\ntwo")
                self.assertEqual((res.end, res.rendered_len), (13, 17))
                self.assertEqual((res.original_len, res.dropped_bytes), (24, 11))
                self.assertTrue(res.was_truncated and res.closes_fence)
                self.assertEqual(bytes(res.slice(raw)), raw[:13])

    def test_input_that_fits_is_returned_as_it_is(self):
        # Even if it leaves a fence open. A `str` is not copied either.
        for text in ("", "plain", "```\nopen", self.DOCUMENT):
            size = len(text.encode("utf-8"))
            for res in (
                strfence.markdown.clamp_markdown(text, size),
                strfence.markdown.clamp_markdown_for_suffix(text, size, 5),
            ):
                self.assertIs(res.text, text)
                self.assertIs(res.body, text)
                self.assertEqual((res.end, res.rendered_len, res.dropped_bytes), (size, size, 0))
                self.assertFalse(res.was_truncated or res.closes_fence)
            chunks = strfence.markdown.chunk_markdown(text, size + 1)
            self.assertEqual([chunk.text for chunk in chunks], [text] if text else [])

    def test_clamp_describes_the_text_it_returns(self):
        raw = self.DOCUMENT.encode("utf-8")
        seen = set()
        for cap in range(len(raw) + 2):
            res = strfence.markdown.clamp_markdown(self.DOCUMENT, cap)
            seen.add((res.was_truncated, res.closes_fence))
            self.assertLessEqual(res.rendered_len, cap)
            self.assertEqual(res.rendered_len, len(res.text.encode("utf-8")))
            self.assertEqual(res.body.encode("utf-8"), raw[: res.end])
            self.assertEqual(bytes(res.slice(raw)), raw[: res.end])
            self.assertTrue(res.text.startswith(res.body))
            self.assertEqual(res.closes_fence, res.text != res.body)
            for data in self._inputs(self.DOCUMENT):
                self.assertEqual(strfence.markdown.clamp_markdown(data, cap), res)
                # The suffix costs room only when something is cut.
                self.assertEqual(
                    strfence.markdown.clamp_markdown_for_suffix(data, cap, 4),
                    strfence.markdown.clamp_markdown(data, max(cap - 4, 0)) if cap < len(raw) else res,
                )
        self.assertEqual(seen, {(True, True), (True, False), (False, False)})
        # The same text taken from a longer input is another result, and so is other text.
        clamp = strfence.markdown.clamp_markdown
        self.assertEqual(clamp("ab\ncd", 3).text, clamp("ab\ncde", 3).text)
        self.assertNotEqual(clamp("ab\ncd", 3), clamp("ab\ncde", 3))
        self.assertNotEqual(clamp("ab\ncd", 3), clamp("xy\ncd", 3))

    def test_chunks_close_and_reopen_the_fence_they_split(self):
        raw = self.CODE.encode("utf-8")
        for data in self._inputs(self.CODE):
            with self.subTest(data=type(data).__name__):
                first, second = strfence.markdown.chunk_markdown(data, 21)
                self.assertEqual(first.text, "```sh\none\ntwo\n```")
                self.assertEqual(second.text, "```sh\nthree\n```\n")
                self.assertEqual((str(first), str(second)), (first.text, second.text))
                self.assertEqual((first.body, second.body), ("```sh\none\ntwo\n", "three\n```\n"))
                self.assertEqual((first.start, first.end, first.rendered_len), (0, 14, 17))
                self.assertEqual((second.start, second.end, second.rendered_len), (14, 24, 16))
                self.assertEqual((first.reopens_fence, first.closes_fence), (False, True))
                self.assertEqual((second.reopens_fence, second.closes_fence), (True, False))
                self.assertEqual(bytes(second.slice(raw)), raw[14:24])
                self.assertEqual(second.slice(bytearray(raw)).nbytes, 10)
                with self.assertRaises(ValueError):
                    second.slice(raw[:23])
                with self.assertRaises(TypeError):
                    second.slice(self.CODE)

    def test_chunks_join_to_the_input(self):
        raw = self.DOCUMENT.encode("utf-8")
        flags = set()
        for limit in range(self._smallest_limit(self.DOCUMENT), len(raw) + 2):
            chunks = list(strfence.markdown.chunk_markdown(self.DOCUMENT, limit))
            flags.update((chunk.reopens_fence, chunk.closes_fence) for chunk in chunks)
            self.assertEqual("".join(chunk.body for chunk in chunks), self.DOCUMENT)
            self.assertEqual([0] + [chunk.end for chunk in chunks], [chunk.start for chunk in chunks] + [len(raw)])
            for chunk in chunks:
                self.assertLessEqual(chunk.rendered_len, limit)
                self.assertEqual(chunk.rendered_len, len(chunk.text.encode("utf-8")))
                self.assertEqual(chunk.body.encode("utf-8"), raw[chunk.start : chunk.end])
                self.assertEqual(bytes(chunk.slice(raw)), raw[chunk.start : chunk.end])
                self.assertIn(chunk.body, chunk.text)
            for data in self._inputs(self.DOCUMENT):
                self.assertEqual(list(strfence.markdown.chunk_markdown(data, limit)), chunks)
        self.assertLessEqual({(False, True), (True, False)}, flags)
        # The same text from another place in the input is another chunk, and so is other text.
        one, two = strfence.markdown.chunk_markdown("ab\nab\n", 3)
        self.assertEqual(one.text, two.text)
        self.assertNotEqual(one, two)
        self.assertNotEqual(one, next(strfence.markdown.chunk_markdown("xy\nxy\n", 3)))

    def test_errors_are_raised_by_the_call(self):
        clamp, chunk = strfence.markdown.clamp_markdown, strfence.markdown.chunk_markdown
        self.assertEqual(list(chunk("", 1)), [])
        # A zero limit comes first, then malformed bytes, even past the cap, then the limit.
        for data in ("", b"", b"\xff", bytearray(b"\xff"), memoryview(b"\xff")):
            with self.assertRaises(strfence.ZeroLimitError):
                chunk(data, 0)
        raw = b"```\na\xff"
        for data in (raw, bytearray(raw), memoryview(raw)):
            for call in (chunk, clamp):
                with self.assertRaises(strfence.StrfenceUtf8Error) as ctx:
                    call(data, 1)
                self.assertEqual((ctx.exception.valid_up_to, ctx.exception.error_len), (5, 1))

        text = f"{CANARY}\n\n```\n{CANARY}\n{CANARY}\n```\n"
        with self.assertRaises(strfence.LimitTooSmallError) as ctx:
            chunk(text, 9)
        self.assertEqual((ctx.exception.offset, ctx.exception.limit), (text.index("```"), 9))
        self.assertNotIn(CANARY, str(ctx.exception))
        self.assertEqual("".join(c.body for c in chunk(text, ctx.exception.required)), text)

        for call in (chunk, clamp):
            with self.assertRaises(BufferError):
                call(memoryview(b"abcdef")[::2], 2)
            with self.assertRaises(TypeError):
                call(123, 2)

    def test_iterator_holds_its_input(self):
        text = self.DOCUMENT * 3
        raw = text.encode("utf-8")
        # A mutable input is copied, so it is free again when the call returns.
        data = bytearray(raw)
        chunks = strfence.markdown.chunk_markdown(data, 30)  # too small for the first code block
        self.assertIs(iter(chunks), chunks)
        self.assertEqual(repr(chunks), f"MarkdownChunkIterator(remaining_bytes={len(raw)}, limit=30)")
        data[:] = b"X"
        bodies = []
        for chunk in chunks:
            bodies.append(chunk.body)
            self.assertEqual(repr(chunks), f"MarkdownChunkIterator(remaining_bytes={len(raw) - chunk.end}, limit=30)")
        self.assertEqual("".join(bodies), text)
        self.assertEqual(list(chunks), [])

        # A `str` or `bytes` is read in place and kept alive instead. A subclass instance could
        # refer back to the iterator, and that cycle would never be collected, so it is copied.
        class Text(str):
            pass

        class Data(bytes):
            pass

        for data, kept in ((text, 1), (raw, 1), (Text(text), 0), (Data(raw), 0)):
            with self.subTest(data=type(data).__name__):
                owners = sys.getrefcount(data)
                chunks = strfence.markdown.chunk_markdown(data, 30)
                self.assertEqual(sys.getrefcount(data), owners + kept)
                self.assertEqual("".join(chunk.body for chunk in chunks), text)
                del chunks
                self.assertEqual(sys.getrefcount(data), owners)


class TestFailedAllocations(unittest.TestCase):
    """A call that runs out of memory keeps its text, or the handle says that text is missing."""

    def setUp(self):
        try:
            import _testcapi
        except ImportError:
            self.skipTest("this Python comes without _testcapi")
        self.hooks = _testcapi

    def failed(self, prepare, call):
        """Returns a handle for each Python allocation of `call(handle)`, which failed there."""
        handles = []
        for allocation in range(20):  # every call here makes fewer
            handle = prepare()
            try:
                self.hooks.set_nomemory(allocation, allocation + 1)
                call(handle)
            except MemoryError:
                handles.append(handle)
            finally:
                self.hooks.remove_mem_hooks()
        self.assertTrue(handles)
        return handles

    def test_markdown_steps_keep_their_chunk(self):
        make = lambda: strfence.markdown.chunk_markdown(TestMarkdown.CODE, 21)
        for chunks in self.failed(make, next):
            self.assertEqual(list(chunks), list(make()))

    def test_streams_report_text_that_was_not_delivered(self):
        def make(kind, data):
            def prepare():
                handle = kind()
                with contextlib.suppress(strfence.StrfenceUtf8Error):
                    getattr(handle, "write" if kind is writer else "push")(data)
                return handle

            return prepare

        chunker, writer = lambda: strfence.StreamChunker(8), lambda: strfence.ChunkWriter(io.BytesIO(), 8)
        clamper = lambda: strfence.StreamClamper(4)
        cut = clamper()
        cut.push(b"abcdef")
        for kind, data, call, rest, left in (
            (clamper, b"abcdef", lambda c: c.finish(), "finish", cut.finish()),
            (chunker, b"abcdef", lambda c: c.push(b"ghijkl"), "finish", ["abcdef"]),
            (chunker, b"abcdef", lambda c: c.flush(), "finish", ["abcdef"]),
            (chunker, b"abcdef\xff", lambda c: c.recover(), "recover", "abcdef"),
            (writer, b"abcdef\xff", lambda w: w.recover(), "recover", "abcdef"),
        ):
            for handle in self.failed(make(kind, data), call):
                with self.subTest(handle=type(handle).__name__, rest=rest):
                    try:
                        self.assertEqual(getattr(handle, rest)(), left)
                    except MemoryError:
                        self.assertIn("state='failed'", repr(handle))


class TestSecondInterpreter(unittest.TestCase):
    def test_import_raises_an_import_error(self):
        try:
            import _interpreters  # noqa: F401
        except ImportError:
            self.skipTest("this Python comes without _interpreters")
        path = f"import sys; sys.path[:] = {sys.path!r}\n"
        inner = path + "try: import strfence\nexcept ImportError: pass"
        code = path + (
            "import _interpreters, strfence\n"
            "other = _interpreters.create('legacy')\n"
            f"failure = _interpreters.exec(other, {inner!r})\n"
            "_interpreters.destroy(other)\n"
            "sys.exit(failure and f'{failure.type.__name__}: {failure.msg}')"
        )
        run = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, timeout=120)
        self.assertEqual((run.returncode, run.stderr), (0, ""))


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
            strfence.cstr.clamp_until_nul_plan(f"{CANARY}\x00x", 12),
            strfence.cstr.clamp_until_nul_for_suffix(f"{CANARY}abcdefgh", 12, 3),
            strfence.cstr.write_cstr_prefix_for_suffix(bytearray(8), CANARY, "..."),
            strfence.cstr.clamp_nul_sanitized(f"{CANARY}\x00x", 12),
            strfence.cstr.clamp_nul_sanitized_for_suffix(f"{CANARY}\x00x", 12, 3),
            strfence.cstr.write_nul_sanitized(dst, CANARY),
            strfence.chunk(CANARY, 8),
            strfence.markdown.clamp_markdown(f"```{CANARY}\n{CANARY}\n{CANARY}", 60),
            strfence.markdown.chunk_markdown(f"{CANARY}\n{CANARY}", 40),
            next(strfence.markdown.chunk_markdown(f"{CANARY}\n{CANARY}", 40)),
            strfence.truncate_chars(CANARY, 8),
            strfence.truncate_chars_for_suffix(CANARY, 8, 2),
        ]

        validator = strfence.Utf8StreamValidator()
        validator.push(CANARY.encode("utf-8"))
        clamper = strfence.StreamClamper(40, suffix=f"{CANARY}_suffix")
        clamper.push(CANARY.encode("utf-8") * 2)
        chunker = strfence.StreamChunker(8)
        chunker.push(CANARY.encode("utf-8"))
        objects.extend([validator, clamper, chunker, clamper.finish()])

        json_writer = strfence.json.JsonWriter(40, suffix=f"{CANARY}_suffix")
        json_writer.write(CANARY * 2)
        url_writer = strfence.url.UrlWriter(16)
        url_writer.write(CANARY)
        xml_writer = strfence.xml.XmlWriter(16)
        xml_writer.write(CANARY)
        cstr_writer = strfence.cstr.CStrWriter(16, suffix=f"{CANARY}_suffix")
        cstr_writer.write(CANARY)
        bounded = strfence.writer.BoundedWriter(16, suffix="...")
        bounded.write(CANARY)
        sink = io.BytesIO()
        chunk_writer = strfence.ChunkWriter(sink, 8)
        chunk_writer.write(CANARY.encode("utf-8"))
        objects.extend(
            [
                json_writer,
                url_writer,
                xml_writer,
                cstr_writer,
                bounded,
                chunk_writer,
                json_writer.finish(),
                url_writer.finish(),
                xml_writer.finish(),
                cstr_writer.finish(),
                bounded.finish(),
                strfence.io.clamp_reader(io.BytesIO(CANARY.encode("utf-8")), 8),
            ]
        )
        chunk_writer.finish()

        for obj in objects:
            r = repr(obj)
            self.assertNotIn(CANARY, r)
            self.assertNotIn("CONFIDENTIAL", r)

    def test_pyi_stub_parity(self):
        pyi_path = Path(strfence.__file__).with_suffix(".pyi")
        py_typed_path = pyi_path.with_name("py.typed")
        self.assertTrue(py_typed_path.is_file(), "missing PEP 561 py.typed marker")
        self.assertEqual(py_typed_path.read_text(encoding="utf-8"), "")
        tree = ast.parse(pyi_path.read_text(encoding="utf-8"))

        def stub_defs(body):
            # What a stub module defines, by name. `from .x import y as y` is a re-export.
            defs = {}
            for node in body:
                if isinstance(node, (ast.FunctionDef, ast.ClassDef)):
                    defs[node.name] = node
                elif isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
                    defs[node.target.id] = node
                elif isinstance(node, ast.ImportFrom):
                    defs.update((a.asname, node) for a in node.names if a.asname == a.name)
            return defs

        top_defs = stub_defs(tree.body)
        for name in strfence.__all__:
            self.assertIn(name, top_defs, f"missing {name} in __init__.pyi")
        self.assertEqual(sorted(strfence.__all__), sorted(set(strfence.__all__)))

        def stub_args(fn_node):
            # The parameter shape a stub declares: names, `/` after positional-only parameters,
            # `*name` or a bare `*` before keyword-only parameters, and `**kwarg`. Overloads
            # share a name; the runtime signature matches every overload's shape.
            args = fn_node.args
            shape = [a.arg for a in args.posonlyargs]
            if args.posonlyargs:
                shape.append("/")
            shape += [a.arg for a in args.args]
            kwonly = [a.arg for a in args.kwonlyargs]
            if args.vararg is not None:
                shape.append("*" + args.vararg.arg)
            elif kwonly:
                shape.append("*")
            shape += kwonly
            if args.kwarg is not None:
                shape.append("**" + args.kwarg.arg)
            return shape

        def runtime_params(fn, drop_self=False):
            # The same shape list, read from a runtime callable's parameter kinds. PyO3 exposes
            # `self` positional-only, so `drop_self` removes it before the `/` is placed.
            params = list(inspect.signature(fn).parameters.values())
            if drop_self:
                params = params[1:]
            posonly = [p.name for p in params if p.kind is inspect.Parameter.POSITIONAL_ONLY]
            shape = list(posonly)
            if posonly:
                shape.append("/")
            shape += [p.name for p in params if p.kind is inspect.Parameter.POSITIONAL_OR_KEYWORD]
            kwonly = [p.name for p in params if p.kind is inspect.Parameter.KEYWORD_ONLY]
            varpos = [p.name for p in params if p.kind is inspect.Parameter.VAR_POSITIONAL]
            if varpos:
                shape += ["*" + name for name in varpos]
            elif kwonly:
                shape.append("*")
            shape += kwonly
            shape += ["**" + p.name for p in params if p.kind is inspect.Parameter.VAR_KEYWORD]
            return shape

        for fname in (
            "truncate",
            "truncate_for_suffix",
            "truncate_chars",
            "truncate_chars_for_suffix",
            "floor_char_boundary",
            "chunk",
        ):
            stub_params = stub_args(top_defs[fname])
            rt_params = runtime_params(getattr(strfence, fname))
            self.assertEqual(stub_params, rt_params, fname)

        # The runtime is the source of truth for those shapes: `output` is keyword-only, so
        # passing it positionally is a `TypeError` before any byte is consumed.
        with self.assertRaises(TypeError):
            strfence.chunk("abc", 1, "bytes")
        chunker = strfence.StreamChunker(4)
        for call in (
            lambda: chunker.push(b"", "bytes"),
            lambda: chunker.flush("bytes"),
            lambda: chunker.finish("bytes"),
            lambda: chunker.recover("bytes"),
        ):
            with self.assertRaises(TypeError):
                call()
        self.assertEqual(chunker.push(b"ok") + chunker.finish(), ["ok"])

        for exc_name, base_cls in (
            ("StrfenceError", ValueError),
            ("StrfenceUtf8Error", strfence.StrfenceError),
            ("ChunkError", strfence.StrfenceError),
            ("ZeroLimitError", strfence.ChunkError),
            ("CharacterTooWideError", strfence.ChunkError),
            ("LimitTooSmallError", strfence.ChunkError),
            ("BufferTooSmallError", strfence.StrfenceError),
            ("StreamFinishedError", strfence.StrfenceError),
            ("InputLimitExceededError", strfence.StrfenceError),
        ):
            self.assertTrue(issubclass(getattr(strfence, exc_name), base_cls), exc_name)

        # Each class carries exactly the attributes the status and exception
        # vocabulary table in docs/architecture.md documents, and no payload.
        with self.assertRaises(strfence.StrfenceUtf8Error) as utf8_ctx:
            strfence.truncate(b"ok\xfftail", 2)
        self.assertEqual(
            (utf8_ctx.exception.valid_up_to, utf8_ctx.exception.error_len, utf8_ctx.exception.chunks),
            (2, 1, []),
        )
        with self.assertRaises(strfence.ZeroLimitError) as zero_ctx:
            strfence.chunk(CANARY, 0)
        self.assertNotIn(CANARY, repr(zero_ctx.exception))
        with self.assertRaises(strfence.CharacterTooWideError) as wide_ctx:
            strfence.chunk("Go🦀!", 3)
        self.assertEqual(
            (wide_ctx.exception.offset, wide_ctx.exception.required, wide_ctx.exception.limit),
            (2, 4, 3),
        )
        with self.assertRaises(strfence.LimitTooSmallError) as narrow_ctx:
            strfence.markdown.chunk_markdown("Go🦀!", 3)
        self.assertEqual(
            (narrow_ctx.exception.offset, narrow_ctx.exception.required, narrow_ctx.exception.limit),
            (2, 4, 3),
        )
        with self.assertRaises(strfence.BufferTooSmallError) as small_ctx:
            strfence.StreamChunker(3)
        self.assertEqual(small_ctx.exception.provided, 3)
        finished = strfence.Utf8StreamValidator()
        finished.finish()
        with self.assertRaises(strfence.StreamFinishedError) as finished_ctx:
            finished.push(b"x")
        self.assertEqual(str(finished_ctx.exception), "stream has already finished")
        with self.assertRaises(strfence.InputLimitExceededError) as limit_ctx:
            strfence.io.clamp_reader(io.BytesIO(CANARY.encode("utf-8")), 64, max_input_bytes=3)
        self.assertEqual(limit_ctx.exception.max_input_bytes, 3)
        self.assertNotIn(CANARY, str(limit_ctx.exception))

        submodules = (
            "preview",
            "utf16",
            "json",
            "csv",
            "url",
            "xml",
            "markdown",
            "cstr",
            "hygiene",
            "writer",
            "io",
        )
        nested_classes = []
        stub_trees = [tree]
        for sub_name in submodules:
            sub_mod = getattr(strfence, sub_name)
            # Each submodule has a stub file of its own, or a type checker rejects
            # `import strfence.json`.
            self.assertIsInstance(top_defs[sub_name], ast.ImportFrom, sub_name)
            sub_path = pyi_path.with_name(f"{sub_name}.pyi")
            stub_trees.append(ast.parse(sub_path.read_text(encoding="utf-8")))
            stub_entries = stub_defs(stub_trees[-1].body)
            runtime_entries = {
                k: v for k, v in vars(sub_mod).items() if not k.startswith("_")
            }
            self.assertEqual(set(stub_entries), set(runtime_entries), sub_name)
            for name, runtime_val in runtime_entries.items():
                stub_node = stub_entries[name]
                if isinstance(runtime_val, type):
                    self.assertIsInstance(stub_node, ast.ClassDef, f"{sub_name}.{name}")
                    nested_classes.append((f"{sub_name}.{name}", runtime_val, stub_node))
                    continue
                if callable(runtime_val):
                    self.assertIsInstance(stub_node, ast.FunctionDef, f"{sub_name}.{name}")
                    stub_params = stub_args(stub_node)
                    rt_params = runtime_params(runtime_val)
                    self.assertEqual(stub_params, rt_params, f"{sub_name}.{name}")
                else:
                    self.assertIsInstance(stub_node, ast.AnnAssign, f"{sub_name}.{name}")

        top_classes = (
            "ClampResult",
            "EscapedClampResult",
            "CsvClampResult",
            "UrlClampResult",
            "Utf16ClampResult",
            "MarkdownClampResult",
            "MarkdownChunk",
            "EscapedWriteResult",
            "CsvWriteResult",
            "UrlWriteResult",
            "CStrWriteResult",
            "UntilNulPlan",
            "NulSanitizedClampResult",
            "NulSanitizedWriteResult",
            "EncodedWriteResult",
            "BoundedWriteResult",
            "BoundedCStrResult",
            "OwnedStreamClamp",
            "ChunkIterator",
            "BytesChunkIterator",
            "MarkdownChunkIterator",
            "Utf8StreamValidator",
            "StreamClamper",
            "StreamChunker",
        )
        class_checks = [(name, getattr(strfence, name), top_defs[name]) for name in top_classes]
        # The sink writer lives in `strfence.io` and is re-exported at the top level. Its
        # `deliver` helper writes unchecked bytes to the sink, so it is not a Python method.
        self.assertIs(strfence.ChunkWriter, strfence.io.ChunkWriter)
        self.assertFalse(hasattr(strfence.io.ChunkWriter, "deliver"))
        # A variable of type `Type[...]` is no class to a type checker, so the stub imports it.
        self.assertEqual(getattr(top_defs["ChunkWriter"], "module", None), "io")
        class_checks.extend(nested_classes)
        for qualname, rt_cls, stub_cls in class_checks:
            stub_members = {
                n.name
                for n in stub_cls.body
                if isinstance(n, ast.FunctionDef) and n.name != "__init__"
            }
            rt_members = {
                k
                for k in vars(rt_cls)
                if not k.startswith("_")
                or k
                in (
                    "__iter__",
                    "__next__",
                    "__repr__",
                    "__eq__",
                    "__hash__",
                    "__str__",
                    "__enter__",
                    "__exit__",
                )
            }
            self.assertTrue(
                stub_members.issubset(rt_members),
                f"{qualname}: stub members {stub_members - rt_members} missing at runtime",
            )
            # ...and the other way round, for the public members and the dunders the stub
            # mirrors alike, so an internal helper exported as a method fails here, and so
            # does a `__hash__` or `__eq__` dropped from the stub.
            self.assertTrue(
                rt_members <= stub_members,
                f"{qualname}: runtime-only members {rt_members - stub_members} missing from the stub",
            )
            # A class that Python code can construct declares the same constructor: the names in
            # order, and how many of them are required.
            ctors = [n for n in stub_cls.body if isinstance(n, ast.FunctionDef) and n.name == "__init__"]
            self.assertEqual(len(ctors), int(rt_cls.__text_signature__ is not None), qualname)
            for ctor in ctors:
                params = inspect.signature(rt_cls).parameters.values()
                self.assertEqual(stub_args(ctor)[1:], runtime_params(rt_cls), qualname)
                self.assertEqual(
                    len(ctor.args.args) - 1 - len(ctor.args.defaults),
                    sum(p.default is p.empty for p in params),
                    f"{qualname}: required constructor parameters",
                )
            # Every ordinary method keeps its parameter shape. `self` is dropped on both sides
            # because PyO3 exposes it positional-only; dunders follow PyO3's own conventions
            # (`__eq__` is `(self, value, /)`) and properties are descriptors at runtime.
            for n in stub_cls.body:
                if not isinstance(n, ast.FunctionDef) or n.name.startswith("_"):
                    continue
                decorators = {d.id for d in n.decorator_list if isinstance(d, ast.Name)}
                if "property" in decorators:
                    continue
                is_static = "staticmethod" in decorators
                self.assertEqual(
                    stub_args(n)[0 if is_static else 1 :],
                    runtime_params(getattr(rt_cls, n.name), drop_self=not is_static),
                    f"{qualname}.{n.name}",
                )

        # Inside a class, an annotation finds an earlier member first: after a property named
        # `bytes`, `-> bytes` means that property and not the type.
        for cls in (n for t in stub_trees for n in ast.walk(t) if isinstance(n, ast.ClassDef)):
            members = set()
            for n in cls.body:
                if isinstance(n, ast.FunctionDef):
                    hints = [a.annotation for a in (*n.args.args, *n.args.kwonlyargs)] + [n.returns]
                    used = {m.id for h in hints if h for m in ast.walk(h) if isinstance(m, ast.Name)}
                    self.assertFalse(used & (members - {n.name}), f"{cls.name}.{n.name}")
                    members.add(n.name)

        # The stub accepts every mutable buffer that the README names as an input.
        aliases = {n.targets[0].id: ast.unparse(n.value) for n in tree.body if isinstance(n, ast.Assign)}
        for alias in ("ReadableBuffer", "WritableBuffer", "TextInput"):
            for exporter in ("bytearray", "memoryview", "array.array[int]", "mmap.mmap"):
                self.assertIn(exporter, aliases[alias], alias)

    def test_submodule_members_are_found_by_their_module_name(self):
        for sub_name in strfence._SUBMODULES:
            module = getattr(strfence, sub_name)
            self.assertEqual(module.__name__, f"strfence.{sub_name}")
            for name, obj in vars(module).items():
                if callable(obj) and not name.startswith("_"):
                    with self.subTest(member=f"{sub_name}.{name}"):
                        # `strfence.json.clamp_json` must not claim to live in the stdlib's `json`.
                        self.assertIs(inspect.getmodule(obj), module)
                        self.assertIs(pickle.loads(pickle.dumps(obj)), obj)


class TestParityAdditions(unittest.TestCase):
    def test_floor_char_boundary(self):
        for payload in ("café!", b"caf\xc3\xa9!", bytearray(b"caf\xc3\xa9!")):
            self.assertEqual(strfence.floor_char_boundary(payload, 0), 0)
            self.assertEqual(strfence.floor_char_boundary(payload, 3), 3)
            self.assertEqual(strfence.floor_char_boundary(payload, 4), 3)
            self.assertEqual(strfence.floor_char_boundary(payload, 5), 5)
            self.assertEqual(strfence.floor_char_boundary(payload, 99), 6)
        self.assertEqual(strfence.floor_char_boundary("\U0001f980", 2), 0)
        self.assertEqual(strfence.floor_char_boundary("", 7), 0)
        # Byte buffers are validated in full, matching `truncate`'s fail-closed contract.
        with self.assertRaises(strfence.StrfenceUtf8Error) as ctx:
            strfence.floor_char_boundary(b"caf\xc3\xa9\xff", 4)
        self.assertEqual(ctx.exception.valid_up_to, 5)
        with self.assertRaises(OverflowError):
            strfence.floor_char_boundary("abc", -1)

    def test_truncate_chars_and_suffix(self):
        res = strfence.truncate_chars("aé€🦀z", 3)
        self.assertEqual(res.text, "aé€")
        self.assertEqual(res.end, 6)
        self.assertEqual(res.original_len, 11)
        self.assertTrue(res.was_truncated)
        self.assertEqual(res.dropped_bytes, 5)

        res = strfence.truncate_chars(b"a\xc3\xa9\xe2\x82\xac\xf0\x9f\xa6\x80z", 3)
        self.assertEqual(res.text, "aé€")
        self.assertEqual(res.end, 6)
        res = strfence.truncate_chars(bytearray(b"hello"), 3)
        self.assertEqual(res.text, "hel")
        self.assertEqual(bytes(res.slice(b"hello")), b"hel")

        fit = strfence.truncate_chars("abc", 9)
        self.assertEqual(fit.text, "abc")
        self.assertFalse(fit.was_truncated)
        self.assertEqual(strfence.truncate_chars("abc", 0).text, "")

        self.assertEqual(strfence.truncate_chars_for_suffix("aé€🦀z", 4, 3).text, "a")
        self.assertEqual(
            strfence.truncate_chars_for_suffix("aé€🦀z", 5, 3).text, "aé€🦀z"
        )
        self.assertFalse(
            strfence.truncate_chars_for_suffix("aé€🦀z", 5, 3).was_truncated
        )
        self.assertEqual(strfence.truncate_chars_for_suffix("hello", 2, 5).text, "")
        self.assertEqual(
            strfence.truncate_chars_for_suffix(b"hello", 2, 5).text, ""
        )

        with self.assertRaises(strfence.StrfenceUtf8Error):
            strfence.truncate_chars(b"ok\xff", 1)

    def test_hygiene_predicates_and_constants(self):
        hyg = strfence.hygiene
        for ch in ("\u202a", "\u202e", "\u202c", "\u061c", "\u200e", "\u2066", "\u2069"):
            self.assertTrue(hyg.is_bidi_control(ch), ch)
        for ch in ("a", "\n", "\x1b", "\u2028"):
            self.assertFalse(hyg.is_bidi_control(ch), ch)
        self.assertEqual(len(hyg.BIDI_CONTROLS), 12)
        for ch in hyg.BIDI_CONTROLS:
            self.assertTrue(hyg.is_bidi_control(ch))
        self.assertEqual(
            sorted(hyg.BIDI_CONTROLS),
            sorted(["\u061c", "\u200e", "\u200f", "\u202a", "\u202b", "\u202c",
                    "\u202d", "\u202e", "\u2066", "\u2067", "\u2068", "\u2069"]),
        )
        self.assertEqual(hyg.LINE_SEPARATOR_CONTROLS, ("\u2028", "\u2029"))

        self.assertTrue(hyg.is_unsafe_display_control("\x00"))
        self.assertTrue(hyg.is_unsafe_display_control("\x7f"))
        self.assertTrue(hyg.is_unsafe_display_control("\x9f"))
        self.assertTrue(hyg.is_unsafe_display_control("\u202e"))
        self.assertFalse(hyg.is_unsafe_display_control("\t"))
        self.assertFalse(hyg.is_unsafe_display_control("\n"))
        self.assertFalse(hyg.is_unsafe_display_control("\r"))
        self.assertFalse(hyg.is_unsafe_display_control("\u2028"))
        # The docstring must describe the predicate as implemented (`src/hygiene.rs`); it
        # used to read as if DEL and bidi controls were exempt, the opposite of the truth.
        doc = hyg.is_unsafe_display_control.__doc__
        self.assertIn("DEL", doc)
        self.assertIn("bidirectional control", doc)
        self.assertIn("other than `\\t`, `\\n`, and `\\r`", doc)
        self.assertNotIn("DEL, or a bidi control", doc)
        self.assertIn("U+2028", doc)  # not flagged here: `is_line_separator_control` covers it

        self.assertTrue(hyg.is_line_separator_control("\u2028"))
        self.assertTrue(hyg.is_line_separator_control("\u2029"))
        self.assertFalse(hyg.is_line_separator_control("\n"))

        for bad in ("", "ab"):
            with self.assertRaises(ValueError):
                hyg.is_bidi_control(bad)
        with self.assertRaises(TypeError):
            hyg.is_bidi_control(0x202E)
        with self.assertRaises(UnicodeEncodeError) as ctx:
            hyg.is_bidi_control("\ud800")
        self.assertNotIn("\ud800", str(ctx.exception))

    def test_bytes_output_modes(self):
        self.assertEqual(list(strfence.chunk("café!", 4)), ["caf", "é!"])
        self.assertEqual(
            list(strfence.chunk("café!", 4, output="bytes")), [b"caf", b"\xc3\xa9!"]
        )
        self.assertEqual(
            list(strfence.chunk(b"caf\xc3\xa9!", 4, output="bytes")),
            [b"caf", b"\xc3\xa9!"],
        )
        self.assertEqual(list(strfence.chunk(bytearray(b"abcdef"), 2, output="bytes")),
                         [b"ab", b"cd", b"ef"])
        self.assertIsInstance(strfence.chunk("abc", 1, output="bytes"),
                              strfence.BytesChunkIterator)
        with self.assertRaises(ValueError):
            strfence.chunk("abc", 1, output="ints")
        self.assertEqual(repr(strfence.chunk("abc", 1, output="bytes")),
                         "BytesChunkIterator(remaining_bytes=3, limit=1)")

        sc = strfence.StreamChunker(4)
        self.assertEqual(sc.push(b"caf\xc3", output="bytes"), [])
        self.assertEqual(sc.push(b"\xa9!", output="bytes"), [b"caf"])
        self.assertEqual(sc.finish(output="bytes"), [b"\xc3\xa9!"])
        sc = strfence.StreamChunker(4)
        self.assertEqual(sc.push(b"caf\xc3"), [])
        self.assertEqual(sc.push(b"\xa9!"), ["caf"])
        self.assertEqual(sc.flush(), ["é!"])
        self.assertEqual(sc.finish(), [])
        with self.assertRaises(ValueError):
            strfence.StreamChunker(4).push(b"", output="bits")

        # Chunks emitted before a malformed byte are attached to the error in the
        # requested output type, and `total_bytes` matches the valid prefix length.
        sc = strfence.StreamChunker(4)
        with self.assertRaises(strfence.StrfenceUtf8Error) as ctx:
            sc.push(b"abcdef\xff", output="bytes")
        self.assertEqual(ctx.exception.chunks, [b"abcd"])
        self.assertEqual(sc.recover(output="bytes"), b"ef")
        self.assertEqual(sc.recover(), None)


class TestResultHashing(unittest.TestCase):
    """Result objects are frozen, compare by value and hash consistently with `__eq__`."""

    @staticmethod
    def _examples():
        """Returns ``(type name, factory)`` pairs: every result type, from each of its producers."""

        def json_writer(text, capacity=16, suffix=""):
            writer = strfence.json.JsonWriter(capacity, suffix=suffix)
            writer.write(text)
            return writer.finish()

        def bounded_writer(text, suffix=""):
            writer = strfence.writer.BoundedWriter(16, suffix=suffix)
            writer.write(text)
            return writer.finish()

        def cstr_writer(text, nul_sanitized=False):
            writer = strfence.cstr.CStrWriter(16, nul_sanitized=nul_sanitized)
            writer.write(text)
            return writer.finish()

        def stream_clamp(data, suffix=""):
            clamper = strfence.StreamClamper(8, suffix=suffix)
            clamper.push(data)
            return clamper.finish()

        big = b"a" * 8192 + b"\xc3\xa9"  # a zero-copy `bytes` prefix above the borrow threshold
        return (
            ("ClampResult", lambda: strfence.truncate("café!", 4)),
            ("ClampResult", lambda: strfence.truncate(b"caf\xc3\xa9!", 4)),
            ("ClampResult", lambda: strfence.truncate("café!", 6)),
            ("ClampResult", lambda: strfence.truncate(big, 8193)),
            ("ClampResult", lambda: strfence.truncate_for_suffix("hello", 5, 3)),
            ("ClampResult", lambda: strfence.truncate_chars("a🦀b", 2)),
            ("ClampResult", lambda: strfence.truncate_chars_for_suffix("a🦀b", 3, 1)),
            ("ClampResult", lambda: strfence.preview.clamp_lines("ab\ncd", 8)),
            ("ClampResult", lambda: strfence.preview.clamp_max_lines("ab\ncd", 1, 8)),
            ("ClampResult", lambda: strfence.preview.clamp_words("ab cd", 4)),
            ("ClampResult", lambda: strfence.cstr.clamp_until_nul("ab\0cd", 8)),
            ("ClampResult", lambda: stream_clamp(b"caf\xc3\xa9!")),
            ("ClampResult", lambda: stream_clamp(b"caf\xc3\xa9 world", suffix="...")),
            ("EscapedClampResult", lambda: strfence.json.clamp_json('a"b', 4)),
            ("EscapedClampResult", lambda: strfence.xml.clamp_xml_for_suffix("a<b", 8, 4)),
            ("CsvClampResult", lambda: strfence.csv.clamp_csv("a,b", 4)),
            ("CsvClampResult", lambda: strfence.csv.clamp_csv_for_suffix("a,b", 8, 2)),
            ("UrlClampResult", lambda: strfence.url.clamp_url("a b", 4)),
            ("Utf16ClampResult", lambda: strfence.utf16.clamp_utf16("a🦀b", 2)),
            ("MarkdownClampResult", lambda: strfence.markdown.clamp_markdown("```\nab\ncd\n```", 11)),
            ("MarkdownClampResult", lambda: strfence.markdown.clamp_markdown_for_suffix(b"ab\ncd", 5, 3)),
            ("MarkdownChunk", lambda: list(strfence.markdown.chunk_markdown("```\nab\ncd\nef\n```", 14))[1]),
            ("EscapedWriteResult", lambda: strfence.json.write_json_into(bytearray(16), 'a"b')),
            ("EscapedWriteResult", lambda: strfence.xml.write_xml_into(bytearray(16), "a<b")),
            ("CsvWriteResult", lambda: strfence.csv.write_csv_into(bytearray(16), "a,b")),
            ("UrlWriteResult", lambda: strfence.url.write_url_into(bytearray(16), "a b")),
            ("CStrWriteResult", lambda: strfence.cstr.write_cstr_prefix(bytearray(16), "abc")),
            ("CStrWriteResult", lambda: strfence.cstr.write_cstr_prefix_for_suffix(bytearray(8), "abcdef", "...")),
            ("UntilNulPlan", lambda: strfence.cstr.clamp_until_nul_plan("ab\0cd", 8)),
            ("UntilNulPlan", lambda: strfence.cstr.clamp_until_nul_for_suffix("abcdefgh", 8, 3)),
            ("NulSanitizedClampResult", lambda: strfence.cstr.clamp_nul_sanitized("a\0b", 8)),
            ("NulSanitizedWriteResult", lambda: strfence.cstr.write_nul_sanitized(bytearray(16), "a\0b")),
            ("EncodedWriteResult", lambda: json_writer('a"b\n')),
            ("EncodedWriteResult", lambda: json_writer('a"b\n' * 10)),
            ("EncodedWriteResult", lambda: json_writer('a"b\n' * 10, suffix="...")),
            ("BoundedWriteResult", lambda: bounded_writer("abcdef", suffix="...")),
            ("BoundedCStrResult", lambda: cstr_writer("a\0b", nul_sanitized=True)),
            ("OwnedStreamClamp", lambda: strfence.io.clamp_reader(io.BytesIO(b"caf\xc3\xa9 world"), 4)),
        )

    def test_result_hash_consistent_with_eq(self):
        seen = set()
        for type_name, make in self._examples():
            with self.subTest(result=type_name):
                x, x2 = make(), make()  # two independent, equal instances
                seen.add(type_name)
                self.assertEqual(type(x).__name__, type_name)
                self.assertIsNotNone(type(x).__hash__)
                self.assertEqual(x, x2)
                self.assertEqual(hash(x), hash(x2))
                self.assertEqual(len({x, x2}), 1)
                self.assertEqual({x: 1}[x2], 1)
        # Every public class that defines `__eq__` is one of these results.
        compared = {
            name
            for name in strfence.__all__
            if isinstance(getattr(strfence, name), type) and "__eq__" in vars(getattr(strfence, name))
        }
        self.assertEqual(seen, compared)
        # Different results stay distinct.
        self.assertEqual(len({strfence.truncate("abc", 2), strfence.truncate("abc", 1)}), 2)

    def test_hash_follows_text_however_it_was_retained(self):
        # Equal text hashes equal whether it was retained from `str`, immutable `bytes`, a
        # writable buffer, or an `array.array`.
        for clamp in (strfence.truncate, strfence.markdown.clamp_markdown):
            for text, cap in (("abc", 3), ("abc\n" * 2000, 5000)):  # `bytes` above 4096 are borrowed
                raw = text.encode("utf-8")
                same = [
                    clamp(payload, cap)
                    for payload in (text, raw, bytearray(raw), memoryview(bytearray(raw)), array.array("B", raw))
                ]
                self.assertEqual(len(set(same)), 1)

    def test_finalized_writer_results_compare_and_hash_their_payload(self):
        def finish(writer, text):
            writer.write(text)
            return writer.finish()

        # Each pair agrees on every count and flag and differs only in its output.
        for make, one, other in (
            (lambda: strfence.json.JsonWriter(8), 'a"', "a\\"),
            (lambda: strfence.url.UrlWriter(8), "a ", "a/"),
            (lambda: strfence.xml.XmlWriter(8), "a<", "a>"),
            (lambda: strfence.writer.BoundedWriter(8), "ab", "cd"),
            (lambda: strfence.cstr.CStrWriter(8), "ab", "cd"),
        ):
            left, right, again = finish(make(), one), finish(make(), other), finish(make(), one)
            with self.subTest(writer=type(make()).__name__):
                self.assertEqual(left.written_bytes, right.written_bytes)
                self.assertNotEqual(left.bytes, right.bytes)
                self.assertNotEqual(left, right)
                self.assertNotEqual(hash(left), hash(right))
                self.assertEqual(left, again)
                self.assertEqual(len({left, right, again}), 2)

        # Output that only happens to equal a suffixed one is still a different result.
        suffixed = strfence.StreamClamper(6, suffix="...")
        suffixed.push(b"abcdefg")
        plain = strfence.StreamClamper(6)
        plain.push(b"abc...")
        suffixed, plain = suffixed.finish(), plain.finish()
        self.assertEqual(suffixed.text, plain.text)
        self.assertNotEqual(suffixed, plain)

    def test_result_attributes_by_family(self):
        # README.md describes this split; `.original_len`, `.was_truncated` and
        # `.dropped_bytes` are on every result but a `MarkdownChunk`, which drops nothing.
        common = {"original_len", "was_truncated", "dropped_bytes"}
        optional = {"end", "text", "slice", "bytes", "written_bytes"}
        clamp = {"end", "text", "slice"}
        write_into = {"end", "written_bytes", "slice"}
        finished = {"end", "text", "bytes", "written_bytes"}
        families = {
            "ClampResult": clamp,
            "EscapedClampResult": clamp,
            "CsvClampResult": clamp,
            "UrlClampResult": clamp,
            "Utf16ClampResult": clamp,
            "NulSanitizedClampResult": clamp,
            "UntilNulPlan": clamp,
            "MarkdownClampResult": clamp,
            "MarkdownChunk": clamp,
            "EscapedWriteResult": write_into,
            "CsvWriteResult": write_into,
            "UrlWriteResult": write_into,
            "CStrWriteResult": write_into,
            "NulSanitizedWriteResult": write_into,
            "EncodedWriteResult": finished,
            "BoundedWriteResult": finished,
            "BoundedCStrResult": finished,
            "OwnedStreamClamp": {"text"},
        }
        seen = set()
        for type_name, make in self._examples():
            with self.subTest(result=type_name):
                result = make()
                seen.add(type_name)
                expected = set() if type_name == "MarkdownChunk" else common
                self.assertEqual({name for name in common if hasattr(result, name)}, expected)
                self.assertEqual({name for name in optional if hasattr(result, name)}, families[type_name])
        self.assertEqual(seen, set(families))


class TestIncrementalWriters(unittest.TestCase):
    def test_json_writer_matches_single_shot(self):
        w = strfence.json.JsonWriter(6)
        self.assertEqual(w.capacity, 6)
        self.assertEqual(w.written_bytes, 0)
        self.assertFalse(w.was_truncated)
        w.write("a")
        w.write("\x00b")
        self.assertEqual(w.written_bytes, 1)
        self.assertEqual(w.retained_raw_bytes, 1)
        self.assertEqual(w.original_len, 3)
        self.assertTrue(w.was_truncated)
        res = w.finish()
        self.assertEqual(res.text, "a")
        self.assertEqual(res.bytes, b"a")
        self.assertEqual(res.written_bytes, 1)
        self.assertEqual(res.end, 1)
        self.assertEqual(res.dropped_bytes, 2)
        with self.assertRaises(strfence.StreamFinishedError):
            w.write("x")
        with self.assertRaises(strfence.StreamFinishedError):
            w.finish()

        # Incremental output across arbitrary splits equals the single-shot writer.
        text = 'msg="café"\n\u2028\x1b'
        for cap in (4, 7, 12, 64):
            single = bytearray(cap)
            expected_cap = strfence.json.write_json_into(single, text)
            w = strfence.json.JsonWriter(cap)
            for piece in ("msg=", '"café"', "\n", "\u2028\x1b"):
                w.write(piece)
                w.write(b"")  # empty writes never latch truncation
            res = w.finish()
            self.assertEqual(res.bytes, bytes(expected_cap.slice(single)), cap)
            self.assertEqual(res.retained_raw_bytes, expected_cap.raw_prefix_len)
            self.assertEqual(res.original_len, expected_cap.original_len)
            self.assertEqual(res.was_truncated, expected_cap.was_truncated)

    def test_url_xml_and_bounded_writers(self):
        w = strfence.url.UrlWriter(8)
        w.write("a ")
        w.write("é")
        res = w.finish()
        self.assertEqual(res.text, "a%20")
        self.assertEqual(res.retained_raw_bytes, 2)
        self.assertEqual(res.original_len, 4)
        self.assertEqual(res.dropped_bytes, 2)
        self.assertTrue(res.was_truncated)

        w = strfence.xml.XmlWriter(8)
        w.write("a&")
        w.write("🦀")
        res = w.finish()
        self.assertEqual(res.text, "a&amp;")
        self.assertEqual(res.written_bytes, 6)
        self.assertTrue(res.was_truncated)

        # Byte input is validated before anything is written (atomic failure).
        w = strfence.xml.XmlWriter(16)
        with self.assertRaises(strfence.StrfenceUtf8Error):
            w.write(b"a\xff")
        self.assertEqual(w.written_bytes, 0)
        self.assertEqual(w.original_len, 0)
        with self.assertRaises(UnicodeEncodeError):
            w.write("a\ud800")
        w.write(b"<ok>")
        self.assertEqual(w.finish().text, "&lt;ok&gt;")

        w = strfence.writer.BoundedWriter(7, suffix="...")
        self.assertEqual(w.suffix, "...")
        self.assertEqual(w.capacity, 7)
        w.write("café")
        w.write(" world")
        self.assertEqual(w.original_len, 11)
        self.assertTrue(w.was_truncated)
        res = w.finish()
        self.assertEqual(res.text, "caf...")
        self.assertEqual(res.bytes, b"caf...")
        self.assertEqual(res.written_bytes, 6)
        self.assertEqual(res.retained_prefix_bytes, 3)
        self.assertEqual(res.dropped_bytes, 8)
        self.assertTrue(res.suffix_applied)

        # Suffix omitted when everything fits; applied only once output overflows.
        w = strfence.writer.BoundedWriter(8, suffix="…")
        w.write("hello")
        res = w.finish()
        self.assertEqual(res.text, "hello")
        self.assertFalse(res.suffix_applied)
        self.assertFalse(res.was_truncated)
        self.assertEqual(res.original_len, 5)

        # Suffix longer than the buffer is dropped without panicking.
        w = strfence.writer.BoundedWriter(2, suffix=".....")
        w.write("abcdef")
        res = w.finish()
        self.assertEqual(res.text, "")
        self.assertFalse(res.suffix_applied)
        self.assertTrue(res.was_truncated)

        # Zero capacity is legal and immediately truncates on the first non-empty write.
        w = strfence.writer.BoundedWriter(0)
        w.write("")
        w.write("x")
        res = w.finish()
        self.assertEqual(res.bytes, b"")
        self.assertEqual(res.original_len, 1)
        with self.assertRaises(OverflowError):
            strfence.writer.BoundedWriter(-1)

    def test_encoded_writers_with_suffix(self):
        text = "a\"é & <b>\n🦀 é\\ z"
        for name, make, encode, clamp in (
            ("JsonWriter", strfence.json.JsonWriter, strfence.json.write_json_into, strfence.json.clamp_json),
            ("UrlWriter", strfence.url.UrlWriter, strfence.url.write_url_into, strfence.url.clamp_url),
            ("XmlWriter", strfence.xml.XmlWriter, strfence.xml.write_xml_into, strfence.xml.clamp_xml),
        ):

            def encoded(raw):
                dst = bytearray(256)
                return bytes(encode(dst, raw).slice(dst))

            full = encoded(text)
            # The last suffix would change if it were encoded, and is longer than small buffers.
            for suffix in ("", "...", "…", '<"%&">'):
                suffix_bytes = suffix.encode("utf-8")
                for capacity in range(len(full) + 2):
                    with self.subTest(writer=name, suffix=suffix, capacity=capacity):
                        writer = make(capacity, suffix=suffix)
                        self.assertEqual(writer.suffix, suffix)
                        for piece in (text[:3], text[3:4], text[4:].encode("utf-8")):
                            writer.write(piece)
                        res = writer.finish()
                        self.assertEqual(writer.suffix, suffix)
                        truncated = len(full) > capacity
                        room = max(capacity - len(suffix_bytes), 0) if truncated else capacity
                        retained = clamp(text, room)
                        applied = truncated and 0 < len(suffix_bytes) <= capacity
                        expected = encoded(retained.text) + (suffix_bytes if applied else b"")
                        self.assertEqual((res.bytes, res.text.encode("utf-8")), (expected, expected))
                        self.assertEqual(res.written_bytes, len(expected))
                        self.assertEqual(
                            (res.end, res.retained_raw_bytes, res.dropped_bytes),
                            (retained.end, retained.end, res.original_len - retained.end),
                        )
                        self.assertEqual((res.was_truncated, res.suffix_applied), (truncated, applied))

        writer = strfence.json.JsonWriter(8, "...")
        writer.write('say "hi"')
        self.assertEqual(
            repr(writer.finish()),
            "EncodedWriteResult(written_bytes=7, retained_raw_bytes=4, original_len=8, "
            "was_truncated=True, suffix_applied=True)",
        )

    def test_suffix_arguments_reject_bad_input_without_quoting_it(self):
        cstr = strfence.cstr
        takers = (
            ("JsonWriter", lambda suffix: strfence.json.JsonWriter(8, suffix=suffix)),
            ("UrlWriter", lambda suffix: strfence.url.UrlWriter(8, suffix=suffix)),
            ("XmlWriter", lambda suffix: strfence.xml.XmlWriter(8, suffix=suffix)),
            ("BoundedWriter", lambda suffix: strfence.writer.BoundedWriter(8, suffix=suffix)),
            ("CStrWriter", lambda suffix: cstr.CStrWriter(8, suffix=suffix)),
            ("StreamClamper", lambda suffix: strfence.StreamClamper(8, suffix=suffix)),
            (
                "write_cstr_prefix_for_suffix",
                lambda suffix: cstr.write_cstr_prefix_for_suffix(bytearray(8), "a", suffix=suffix),
            ),
        )
        for name, take in takers:
            with self.subTest(taker=name):
                with self.assertRaises(UnicodeEncodeError) as ctx:
                    take(f"{CANARY}\ud800")
                self.assertEqual(ctx.exception.object, "")
                self.assertEqual(ctx.exception.start, len(CANARY))
                self.assertNotIn(CANARY, str(ctx.exception) + repr(ctx.exception))
                for bad in (None, 5, b"..."):
                    with self.assertRaises(TypeError):
                        take(bad)
        # The signatures keep showing the real default.
        for callable_ in (
            strfence.json.JsonWriter,
            strfence.url.UrlWriter,
            strfence.xml.XmlWriter,
            strfence.writer.BoundedWriter,
            cstr.CStrWriter,
            strfence.StreamClamper,
            cstr.write_cstr_prefix_for_suffix,
        ):
            self.assertEqual(inspect.signature(callable_).parameters["suffix"].default, "")

    def test_cstr_writer(self):
        w = strfence.cstr.CStrWriter(6, nul_sanitized=True)
        self.assertTrue(w.nul_sanitized)
        self.assertEqual(w.payload_capacity, 5)
        w.write("a\x00")
        w.write("bc")
        self.assertTrue(w.had_nul)
        res = w.finish()
        self.assertEqual(res.text, "a\ufffdb")
        self.assertEqual(res.bytes, b"a\xef\xbf\xbdb")
        self.assertEqual(res.bytes_with_nul, b"a\xef\xbf\xbdb\x00")
        self.assertTrue(res.nul_terminated)
        self.assertTrue(res.had_nul)
        self.assertTrue(res.was_truncated)
        self.assertEqual(res.original_len, 4)
        self.assertEqual(res.retained_raw_bytes, 3)
        self.assertEqual(res.dropped_bytes, 1)

        w = strfence.cstr.CStrWriter(8)
        self.assertFalse(w.nul_sanitized)
        w.write("ab\x00cd")
        res = w.finish()
        self.assertEqual(res.bytes_with_nul, b"ab\x00")
        self.assertTrue(res.had_nul)
        self.assertEqual(res.original_len, 5)

        # Zero capacity: no terminator, nothing written, no panic.
        w = strfence.cstr.CStrWriter(0)
        w.write("x")
        res = w.finish()
        self.assertEqual(res.bytes_with_nul, b"")
        self.assertFalse(res.nul_terminated)
        self.assertTrue(res.was_truncated)

    def test_cstr_writer_with_suffix(self):
        # The suffix is appended only after the payload capacity truncated the output.
        w = strfence.cstr.CStrWriter(5, suffix="...")
        self.assertEqual(w.suffix, "...")
        self.assertEqual(w.payload_capacity, 4)
        w.write("abcdef\x00gh")
        # Before finish the payload holds the retained prefix alone.
        self.assertEqual(w.written_bytes, 1)
        res = w.finish()
        self.assertEqual(res.bytes_with_nul, b"a...\x00")
        self.assertEqual(res.text, "a...")
        self.assertEqual((res.written_bytes, res.retained_raw_bytes, res.end), (4, 1, 1))
        self.assertEqual((res.original_len, res.dropped_bytes), (9, 8))
        self.assertTrue(res.suffix_applied)
        self.assertTrue(res.was_truncated)
        self.assertFalse(res.had_nul)
        self.assertTrue(res.nul_terminated)

        # An interior `\0` stop keeps the whole NUL-fenced prefix and never gains a suffix.
        w = strfence.cstr.CStrWriter(8, suffix="...")
        w.write("ab\x00cd")
        self.assertTrue(w.had_nul)
        res = w.finish()
        self.assertEqual(res.bytes_with_nul, b"ab\x00")
        self.assertTrue(res.had_nul)
        self.assertFalse(res.suffix_applied)

        # Room is reserved only once output overflows, never from the first write.
        w = strfence.cstr.CStrWriter(8, suffix="...")
        w.write("abcde")
        self.assertEqual(w.written_bytes, 5)
        self.assertFalse(w.was_truncated)
        w.write("fg")
        self.assertEqual(w.written_bytes, 7)
        w.write("h")
        self.assertTrue(w.was_truncated)
        self.assertEqual(w.written_bytes, 4)
        res = w.finish()
        self.assertEqual(res.bytes_with_nul, b"abcd...\x00")
        self.assertEqual((res.retained_raw_bytes, res.original_len, res.dropped_bytes), (4, 8, 4))

        # Everything fits: unchanged output, no suffix.
        w = strfence.cstr.CStrWriter(6, suffix="...")
        w.write("caf\xe9")
        res = w.finish()
        self.assertEqual(res.bytes_with_nul, b"caf\xc3\xa9\x00")
        self.assertFalse(res.suffix_applied)
        self.assertFalse(res.was_truncated)

        # A suffix longer than the payload capacity leaves an empty prefix and is omitted.
        w = strfence.cstr.CStrWriter(5, suffix=".....")
        w.write("abcdef")
        res = w.finish()
        self.assertEqual(res.bytes_with_nul, b"\x00")
        self.assertEqual((res.retained_raw_bytes, res.dropped_bytes), (0, 6))
        self.assertFalse(res.suffix_applied)
        self.assertTrue(res.nul_terminated)

        # The sanitized policy never splits a U+FFFD when backing off for the suffix.
        w = strfence.cstr.CStrWriter(8, nul_sanitized=True, suffix="...")
        self.assertTrue(w.nul_sanitized)
        w.write("a\x00\x00b")
        res = w.finish()
        self.assertEqual(res.bytes_with_nul, b"a\xef\xbf\xbd...\x00")
        self.assertEqual((res.retained_raw_bytes, res.original_len), (2, 4))
        self.assertTrue(res.suffix_applied)
        self.assertTrue(res.had_nul)

        # An empty suffix behaves exactly like the plain constructor.
        plain = strfence.cstr.CStrWriter(8).finish()
        res = strfence.cstr.CStrWriter(8, suffix="").finish()
        self.assertEqual(res, plain)
        self.assertFalse(res.suffix_applied)
        self.assertEqual(res.bytes_with_nul, b"\x00")

        # Equality and repr: the suffix flag takes part in `__eq__`, the suffix text never
        # reaches `__repr__`.
        suffixed = strfence.cstr.CStrWriter(5, suffix="...")
        suffixed.write("abcdef")
        a = suffixed.finish()  # b"a...\x00": raw 1, suffix applied
        plain = strfence.cstr.CStrWriter(5)
        plain.write("abcdef")
        b = plain.finish()  # b"abcd\x00": raw 4, no suffix
        self.assertNotEqual(a, b)
        self.assertEqual(a, a)
        self.assertIn("suffix_applied=True", repr(a))
        self.assertIn("suffix_applied=False", repr(b))
        writer = strfence.cstr.CStrWriter(8, suffix="SECRET_SUFFIX")
        self.assertNotIn("SECRET_SUFFIX", repr(writer))

        # A suffix containing NUL is refused.
        with self.assertRaises(ValueError):
            strfence.cstr.CStrWriter(8, suffix=".\x00.")

    def test_cstr_writer_had_nul_describes_the_retained_output(self):
        # Making room for the suffix drops the only replaced NUL, so none is reported.
        w = strfence.cstr.CStrWriter(6, nul_sanitized=True, suffix="...")
        w.write("a\x00b")
        self.assertTrue(w.had_nul)
        w.write("c")
        self.assertFalse(w.had_nul)
        res = w.finish()
        self.assertEqual((res.bytes_with_nul, res.had_nul, res.suffix_applied), (b"a...\x00", False, True))

    def test_getters_after_finish(self):
        # `finish()` takes the core writer out of its slot (writers.rs `WriterState::take`),
        # so every getter that reads the writer reports 0/False afterwards, even values that
        # were non-zero or True right before. This pins the current zeroed readings; keeping
        # the metadata alive after `finish()` would be a behaviour change. The byte accounting
        # lives on the returned result.
        for cls, name in (
            (strfence.json.JsonWriter, "JsonWriter"),
            (strfence.url.UrlWriter, "UrlWriter"),
            (strfence.xml.XmlWriter, "XmlWriter"),
        ):
            with self.subTest(writer=name):
                w = cls(6)
                w.write("abc")
                w.write("defgh")  # plain ASCII passes through all three encoders 1:1
                self.assertEqual((w.capacity, w.written_bytes, w.retained_raw_bytes), (6, 6, 6))
                self.assertEqual((w.original_len, w.was_truncated), (8, True))
                res = w.finish()
                self.assertEqual(
                    (res.text, res.original_len, res.retained_raw_bytes, res.was_truncated),
                    ("abcdef", 8, 6, True),
                )
                self.assertEqual((w.capacity, w.written_bytes, w.retained_raw_bytes), (0, 0, 0))
                self.assertEqual((w.original_len, w.was_truncated), (0, False))
                self.assertEqual(
                    repr(w), f"{name}(capacity=0, written_bytes=0, original_len=0, was_truncated=False)"
                )

        w = strfence.writer.BoundedWriter(7, suffix="...")
        w.write("café")
        w.write(" world")
        self.assertEqual(w.original_len, 11)
        self.assertTrue(w.was_truncated)
        res = w.finish()
        self.assertEqual((res.text, res.original_len, res.was_truncated), ("caf...", 11, True))
        self.assertEqual((w.capacity, w.original_len, w.was_truncated), (0, 0, False))
        self.assertEqual(w.suffix, "...")  # configuration outlives the consumed writer
        self.assertEqual(repr(w), "BoundedWriter(capacity=0, original_len=0, was_truncated=False)")

        w = strfence.cstr.CStrWriter(6, nul_sanitized=True, suffix="")
        w.write("a\x00")
        w.write("bc")
        self.assertEqual(w.payload_capacity, 5)
        self.assertTrue(w.had_nul)
        res = w.finish()
        self.assertEqual(
            (res.original_len, res.retained_raw_bytes, res.was_truncated, res.had_nul),
            (4, 3, True, True),
        )
        self.assertEqual(
            (w.capacity, w.payload_capacity, w.written_bytes, w.retained_raw_bytes, w.original_len),
            (0, 0, 0, 0, 0),
        )
        self.assertEqual((w.was_truncated, w.had_nul), (False, False))
        self.assertTrue(w.nul_sanitized)  # configuration outlives the consumed writer
        self.assertEqual(
            repr(w),
            "CStrWriter(capacity=0, written_bytes=0, original_len=0, was_truncated=False, "
            "nul_sanitized=True, had_nul=False)",
        )


class TestIoAdapters(unittest.TestCase):
    def test_chunk_writer_forwards_complete_chunks(self):
        sink = io.BytesIO()
        w = strfence.ChunkWriter(sink, 4)
        self.assertTrue(w.writable())
        self.assertFalse(w.closed)
        self.assertEqual(w.max_bytes, 4)
        self.assertEqual(w.write(b"caf\xc3"), 4)
        self.assertEqual(sink.getvalue(), b"")
        self.assertEqual(w.write(b"\xa9!"), 2)
        self.assertEqual(sink.getvalue(), b"caf")
        w.flush()
        self.assertEqual(sink.getvalue(), b"caf\xc3\xa9!")
        self.assertEqual(w.total_bytes, 6)
        w.finish()
        self.assertTrue(w.closed)
        self.assertEqual(sink.getvalue(), b"caf\xc3\xa9!")
        with self.assertRaises(ValueError):
            w.write(b"x")
        w.close()  # idempotent

        with strfence.ChunkWriter(io.BytesIO(), 4) as ctx:
            self.assertIs(ctx, ctx)
            ctx.write(b"ok")
        self.assertTrue(ctx.closed)

        with self.assertRaises(strfence.BufferTooSmallError):
            strfence.ChunkWriter(io.BytesIO(), 3)
        with self.assertRaises(TypeError):
            strfence.ChunkWriter(object(), 4)

    def test_chunk_writer_fail_closed_and_recover(self):
        sink = io.BytesIO()
        w = strfence.ChunkWriter(sink, 4)
        with self.assertRaises(strfence.StrfenceUtf8Error) as ctx:
            w.write(b"abcdef\xff")
        self.assertEqual(ctx.exception.valid_up_to, 6)
        self.assertEqual(sink.getvalue(), b"abcd")
        self.assertEqual(w.recover(), "ef")
        self.assertIsNone(w.recover())
        with self.assertRaises(strfence.StrfenceUtf8Error):
            w.write(b"more")
        self.assertEqual(sink.getvalue(), b"abcd")

        sink = io.BytesIO()
        w = strfence.ChunkWriter(sink, 4)
        w.write(b"abc\xc3")
        with self.assertRaises(strfence.StrfenceUtf8Error):
            w.finish()
        self.assertEqual(sink.getvalue(), b"")
        self.assertEqual(w.recover(), "abc")
        self.assertFalse(w.closed)

    def test_chunk_writer_sink_error_latches(self):
        class Exploding:
            def __init__(self):
                self.calls = 0

            def write(self, data):
                self.calls += 1
                raise OSError("disk full")

        sink = Exploding()
        w = strfence.ChunkWriter(sink, 4)
        with self.assertRaises(OSError):
            w.write(b"abcdefgh")
        self.assertEqual(sink.calls, 1)
        with self.assertRaises(OSError):
            w.write(b"x")
        with self.assertRaises(OSError):
            w.finish()
        self.assertEqual(sink.calls, 1)
        self.assertIsNone(w.recover())
        # Closing re-raises the latched sink error but still marks the writer closed.
        with self.assertRaises(OSError):
            w.close()
        self.assertTrue(w.closed)

        class Partial:
            def __init__(self):
                self.received = b""

            def write(self, data):
                self.received += data[:1]
                return 1

        sink = Partial()
        w = strfence.ChunkWriter(sink, 4)
        w.write(b"abcdef")
        w.finish()
        self.assertEqual(sink.received, b"abcdef")

    def test_chunk_writer_repr_before_and_after_finish(self):
        w = strfence.ChunkWriter(io.BytesIO(), 8)
        w.write(b"ab")
        self.assertEqual(
            repr(w), "ChunkWriter(max_bytes=8, total_bytes=2, closed=False, state='open', buffer='owned')"
        )
        w.finish()
        self.assertEqual(
            repr(w), "ChunkWriter(max_bytes=8, total_bytes=2, closed=True, state='finished', buffer='owned')"
        )

        class Exploding:
            def write(self, data):
                raise OSError("disk full")

        w = strfence.ChunkWriter(Exploding(), 8)
        w.write(b"ab")
        with self.assertRaises(OSError):
            w.finish()
        self.assertEqual(
            repr(w), "ChunkWriter(max_bytes=8, total_bytes=2, closed=False, state='failed', buffer='owned')"
        )

    def test_chunk_writer_returns_the_bytes_it_consumed(self):
        class LyingLength(bytes):
            def __len__(self):
                return 99

        w = strfence.ChunkWriter(io.BytesIO(), 8)
        self.assertEqual(w.write(LyingLength(b"abc")), 3)
        self.assertEqual(w.write(memoryview(b"de")), 2)
        self.assertEqual(w.write(array.array("B", b"fgh")), 3)
        self.assertEqual(w.total_bytes, 8)

    @unittest.skipIf(sys.version_info < (3, 12), "__buffer__ needs Python 3.12")
    def test_chunk_writer_accepts_an_exporter_without_len(self):
        class Exporter:
            def __buffer__(self, flags):
                return memoryview(b"abc")

        w = strfence.ChunkWriter(io.BytesIO(), 8)
        self.assertEqual(w.write(Exporter()), 3)

    def test_chunk_writer_cycles_are_collected(self):
        class Sink:
            """Owns its writer and fails on demand."""

            fail = False

            def write(self, data):
                if self.fail:
                    raise OSError("disk full")

        class Scratch(bytearray):
            """A `bytearray` that can hold attributes, and so take part in a cycle."""

        def sink_owns_writer():
            sink = Sink()
            sink.writer = strfence.ChunkWriter(sink, 4)
            return [weakref.ref(sink)]

        def latched_error_holds_the_frame():
            # The traceback of the latched exception leads back to this frame and its `writer`.
            sink = Sink()
            sink.fail = True
            writer = strfence.ChunkWriter(sink, 4, buffer=lent)
            with contextlib.suppress(OSError):
                writer.write(b"abcdefgh")
            return [weakref.ref(sink)]

        def scratch_owns_its_borrowers():
            first, second = Scratch(4), Scratch(4)
            first.owner = strfence.StreamChunker(4, buffer=first)
            second.owner = strfence.ChunkWriter(io.BytesIO(), 4, buffer=second)
            first.owner.push(b"abcdef")
            return [weakref.ref(first), weakref.ref(second)]

        lent = bytearray(4)
        for make in (sink_owns_writer, latched_error_holds_the_frame, scratch_owns_its_borrowers):
            with self.subTest(cycle=make.__name__):
                refs = []
                for _ in range(20):
                    refs += make()
                    gc.collect()
                self.assertEqual([ref() for ref in refs if ref() is not None], [])
        lent.append(0)  # no leaked writer holds the loan any more

    def test_relaying_a_latched_sink_error_does_not_grow_its_traceback(self):
        class Exploding:
            def write(self, data):
                raise OSError("disk full")

        def depth(exc):
            tb, count = exc.__traceback__, 0
            while tb is not None:
                tb, count = tb.tb_next, count + 1
            return count

        w = strfence.ChunkWriter(Exploding(), 4)
        depths, raised = [], []
        for _ in range(5):
            try:
                w.write(b"abcdefgh")
            except OSError as exc:
                depths.append(depth(exc))
                raised.append(exc)
        self.assertEqual(depths, [depths[0]] * 5)
        self.assertTrue(all(exc is raised[0] for exc in raised))  # still the sink's own exception

    def test_chunk_writer_sink_return_value_contract(self):
        # `write_all_to_sink` (io.rs): an int counts the bytes the sink accepted and the
        # remainder is written again, None means the whole chunk was accepted, and anything
        # else fails closed and latches exactly like a sink exception.
        class Recorder:
            def __init__(self, ret):
                self.chunks = []
                self.calls = 0
                self.ret = ret

            def write(self, data):
                self.calls += 1
                self.chunks.append(bytes(data))
                return self.ret(len(data))

        # None is the custom-sink convention for a complete write; `write` still reports the
        # accepted input length. The sink call count is deliberately not pinned: a chunk of at
        # most `max_bytes` is held back until flush or finish.
        sink = Recorder(lambda n: None)
        w = strfence.ChunkWriter(sink, 4)
        self.assertEqual(w.write(b"abcdefgh"), 8)
        w.finish()
        self.assertEqual(b"".join(sink.chunks), b"abcdefgh")
        self.assertTrue(all(len(chunk) <= 4 for chunk in sink.chunks))

        # 0 makes no progress; the error latches and the sink is never called again.
        sink = Recorder(lambda n: 0)
        w = strfence.ChunkWriter(sink, 4)
        with self.assertRaisesRegex(OSError, "made no progress"):
            w.write(b"abcdefgh")
        self.assertEqual(sink.calls, 1)
        with self.assertRaisesRegex(OSError, "made no progress"):
            w.write(b"x")
        with self.assertRaisesRegex(OSError, "made no progress"):
            w.finish()
        self.assertIsNone(w.recover())
        self.assertEqual(sink.calls, 1)

        # Claiming more than the chunk holds would silently drop the tail of the stream.
        sink = Recorder(lambda n: n + 1)
        w = strfence.ChunkWriter(sink, 4)
        with self.assertRaisesRegex(OSError, "reported more bytes than provided"):
            w.write(b"abcdefgh")

        # Anything that is neither a byte count nor None is a type error, not a byte count.
        for bad in ("1", 1.0, -1):
            with self.subTest(returned=bad):
                sink = Recorder(lambda n, bad=bad: bad)
                w = strfence.ChunkWriter(sink, 4)
                with self.assertRaisesRegex(TypeError, "must return an int byte count or None"):
                    w.write(b"abcdefgh")

    def test_reader_returning_none_is_rejected_instead_of_ending_the_input(self):
        # `read_chunk` (io.rs): a non-blocking raw stream returning None would otherwise look
        # like EOF and silently truncate the stream, so every reader entry point fails closed.
        class NoneReader:
            def read(self, n=-1):
                return None

        for entry, call in (
            ("clamp_reader", lambda: strfence.io.clamp_reader(NoneReader(), 4)),
            ("read_utf8_stream strict", lambda: strfence.io.read_utf8_stream(NoneReader(), 8)),
            ("read_utf8_stream replace", lambda: strfence.io.read_utf8_stream(NoneReader(), 8, errors="replace")),
        ):
            with self.subTest(entry=entry), self.assertRaisesRegex(
                BlockingIOError, r"reader\.read\(\) returned None"
            ):
                call()

    def test_reader_must_return_bytes(self):
        class Reader:
            def __init__(self, first):
                self.parts = [first, b""]

            def read(self, size):
                return self.parts.pop(0)

        entry_points = (
            ("clamp_reader", lambda reader: strfence.io.clamp_reader(reader, 8).text),
            ("read_utf8_stream", lambda reader: strfence.io.read_utf8_stream(reader, 8)),
            ("read_utf8_stream lossy", lambda reader: strfence.io.read_utf8_stream(reader, 8, errors="replace")),
        )
        for name, read in entry_points:
            for good in (b"hi", bytearray(b"hi"), memoryview(b"hi"), memoryview(bytearray(b"hi")),
                         array.array("B", b"hi")):
                with self.subTest(entry=name, returned=type(good).__name__):
                    self.assertEqual(read(Reader(good)), "hi")
            # Sequences of integers and wider items are not bytes, even where the values fit.
            for bad in ([104, 105], (104, 105), range(97, 100), array.array("H", [104, 105]),
                        memoryview(array.array("I", [104])), memoryview(b"h-i-")[::2], "hi", 5):
                with self.subTest(entry=name, returned=type(bad).__name__):
                    with self.assertRaisesRegex(TypeError, r"^reader\.read\(\) must return a bytes-like object$"):
                        read(Reader(bad))

    def test_reader_interrupted_error_is_retried(self):
        # `read_chunk` retries an InterruptedError in an unbounded loop, so the fake must raise
        # exactly once: a reader interrupted on every call would hang the suite.
        class InterruptedOnce:
            def __init__(self):
                self.reads = 0
                self.steps = ["raise", b"ok", b""]

            def read(self, n=-1):
                self.reads += 1
                step = self.steps.pop(0)
                if step == "raise":
                    raise InterruptedError("interrupted system call")
                return step

        for entry, call in (
            ("clamp_reader", lambda r: strfence.io.clamp_reader(r, 8).text),
            ("read_utf8_stream strict", lambda r: strfence.io.read_utf8_stream(r, 8)),
            ("read_utf8_stream replace", lambda r: strfence.io.read_utf8_stream(r, 8, errors="replace")),
        ):
            with self.subTest(entry=entry):
                reader = InterruptedOnce()
                self.assertEqual(call(reader), "ok")
                self.assertEqual((reader.reads, reader.steps), (3, []))

    def test_clamp_reader_and_read_utf8_stream(self):
        out = strfence.io.clamp_reader(io.BytesIO(b"caf\xc3\xa9 world"), 4)
        self.assertEqual(out.text, "caf")
        self.assertEqual(out.original_len, 11)
        self.assertEqual(out.dropped_bytes, 8)
        self.assertTrue(out.was_truncated)
        self.assertEqual(str(out), "caf")
        self.assertEqual(out, strfence.io.clamp_reader(io.BytesIO(b"caf\xc3\xa9 world"), 4))

        out = strfence.io.clamp_reader(io.BytesIO(b"hello"), 64)
        self.assertEqual(out.text, "hello")
        self.assertFalse(out.was_truncated)
        out = strfence.io.clamp_reader(io.BytesIO(b""), 4)
        self.assertEqual(out.text, "")
        self.assertEqual(out.original_len, 0)

        with self.assertRaises(strfence.InputLimitExceededError) as ctx:
            strfence.io.clamp_reader(io.BytesIO(b"abcdef"), 2, max_input_bytes=3)
        self.assertEqual(ctx.exception.max_input_bytes, 3)
        self.assertNotIn("abcdef", str(ctx.exception))
        out = strfence.io.clamp_reader(io.BytesIO(b"abcdef"), 2, max_input_bytes=6)
        self.assertEqual(out.text, "ab")
        self.assertEqual(out.original_len, 6)

        with self.assertRaises(strfence.StrfenceUtf8Error):
            strfence.io.clamp_reader(io.BytesIO(b"ok\xff"), 8)
        with self.assertRaises(strfence.StrfenceUtf8Error):
            strfence.io.clamp_reader(io.BytesIO(b"abc\xc3"), 8)

        class Chunky:
            def __init__(self, payload, size):
                self.payload = payload
                self.size = size

            def read(self, n=-1):
                if not self.payload:
                    return b""
                out, self.payload = self.payload[: self.size], self.payload[self.size :]
                return out

        payload = "日本語 abc".encode("utf-8")
        out = strfence.io.clamp_reader(Chunky(payload, 1), 5)
        self.assertEqual(out.text, "日")
        self.assertEqual(out.original_len, len(payload))

        with self.assertRaises(TypeError):
            strfence.io.clamp_reader(object(), 4)
        with self.assertRaises(TypeError):
            strfence.io.clamp_reader(io.StringIO("abc"), 4)

        self.assertEqual(
            strfence.io.read_utf8_stream(io.BytesIO("café 日本".encode("utf-8")), 64),
            "café 日本",
        )
        self.assertEqual(strfence.io.read_utf8_stream(io.BytesIO(b""), 0), "")
        with self.assertRaises(strfence.InputLimitExceededError):
            strfence.io.read_utf8_stream(io.BytesIO(b"abcdef"), 3)
        with self.assertRaises(strfence.StrfenceUtf8Error):
            strfence.io.read_utf8_stream(io.BytesIO(b"abc\xff"), 8)

        # Reading beyond a 8 KiB chunk exercises the multi-read loop.
        big = ("x" * 20_000 + "é").encode("utf-8")
        out = strfence.io.clamp_reader(io.BytesIO(big), 5)
        self.assertEqual(out.text, "xxxxx")
        self.assertEqual(out.original_len, len(big))
        self.assertEqual(strfence.io.read_utf8_stream(io.BytesIO(big), len(big)),
                         big.decode("utf-8"))

    def test_read_utf8_stream_opt_in_error_handlers(self):
        read = strfence.io.read_utf8_stream
        # Invalid start byte, a truncated sequence, and an encoded surrogate.
        lossy = b"caf\xc3\xa9 \xff ok \xe2\x82 end \xc3 \xed\xa0\x80"
        self.assertEqual(
            inspect.signature(read).parameters["errors"].default, "strict"
        )

        class ByteReader:
            """Returns one byte per read and counts the calls."""

            def __init__(self, payload):
                self.payload = payload
                self.reads = 0

            def read(self, n=-1):
                self.reads += 1
                out, self.payload = self.payload[:1], self.payload[1:]
                return out

        # The default, None, and "strict" stay fail-closed and fail fast: the reader is not
        # consulted again once an invalid chunk has been seen.
        strict = ByteReader(b"a\xffb")
        with self.assertRaises(strfence.StrfenceUtf8Error) as ctx:
            read(strict, 64)
        self.assertEqual(ctx.exception.valid_up_to, 1)
        self.assertEqual(strict.reads, 2)
        for errors in (None, "strict"):
            with self.subTest(errors=errors), self.assertRaises(strfence.StrfenceUtf8Error):
                read(io.BytesIO(lossy), 64, errors=errors)

        # Every opt-in handler yields exactly what bytes.decode yields for the same bytes,
        # including the exception raised by an encode-only handler. Only the message of a
        # `UnicodeDecodeError` differs: it quotes the input, which strfence leaves out.
        def outcome(call):
            try:
                return "ok", call()
            except UnicodeDecodeError as exc:
                return "raises", type(exc), exc.encoding, exc.start, exc.end, exc.reason
            except Exception as exc:  # the stdlib result is the oracle, whatever it is
                return "raises", type(exc), str(exc)

        for handler in (
            "replace",
            "ignore",
            "backslashreplace",
            "surrogateescape",
            "surrogatepass",
            "xmlcharrefreplace",
        ):
            with self.subTest(handler=handler):
                self.assertEqual(
                    outcome(lambda: read(io.BytesIO(lossy), 64, errors=handler)),
                    outcome(lambda: lossy.decode("utf-8", handler)),
                )

        # Lossy mode reads the whole bounded stream before decoding, so a sequence split
        # across reads is still one character, and surrogateescape round-trips the bytes.
        self.assertEqual(read(ByteReader(b"a\xff\xe2\x82\xac"), 64, errors="replace"), "a\ufffd€")
        self.assertEqual(
            read(io.BytesIO(lossy), 64, errors="surrogateescape").encode(
                "utf-8", "surrogateescape"
            ),
            lossy,
        )
        big = b"x" * 20_000 + b"\xff" + "é".encode("utf-8")
        self.assertEqual(
            read(io.BytesIO(big), len(big), errors="replace"), big.decode("utf-8", "replace")
        )

        # A handler registered with codecs.register_error is honoured like any other.
        codecs.register_error("strfence_test_drop", lambda exc: ("", exc.end))
        self.assertEqual(read(io.BytesIO(b"a\xffb\xffc"), 64, errors="strfence_test_drop"), "abc")

        # A handler that rejects the input does not hand all of it to whoever logs the error.
        def reraise(exc):
            raise exc

        codecs.register_error("strfence_test_reraise", reraise)
        secret = CANARY.encode("utf-8") + b"\xff"
        for handler in ("surrogatepass", "strfence_test_reraise"):
            with self.subTest(handler=handler), self.assertRaises(UnicodeDecodeError) as ctx:
                read(io.BytesIO(secret), 64, errors=handler)
            self.assertEqual((ctx.exception.start, ctx.exception.object), (len(CANARY), b""))
            self.assertNotIn(CANARY, repr(ctx.exception) + str(ctx.exception))

        # The input ceiling applies to the raw bytes in lossy mode too.
        with self.assertRaises(strfence.InputLimitExceededError) as ctx:
            read(io.BytesIO(b"abcde\xff"), 4, errors="replace")
        self.assertEqual(ctx.exception.max_input_bytes, 4)
        self.assertEqual(read(io.BytesIO(b"a\xffb"), 3, errors="replace"), "a\ufffdb")
        self.assertEqual(read(io.BytesIO(b""), 0, errors="ignore"), "")

        # A bad handler name or type is rejected before anything is read.
        class Unread:
            def read(self, n=-1):
                raise AssertionError("reader.read() must not be called")

        with self.assertRaises(LookupError):
            read(Unread(), 64, errors="no-such-handler")
        with self.assertRaises(TypeError):
            read(Unread(), 64, errors=1)


def _writer_subject(make, readers):
    """Uniform surface over an incremental writer: ``(obj, write, probe, finish)``.

    ``probe`` reads every listed read-only property and ``repr``; ``finish`` reports
    ``(output_bytes, raw_bytes_in, encoded_bytes_out, was_truncated)``.
    """
    obj = make()

    def probe():
        return [getattr(obj, attr) for attr in readers] + [repr(obj)]

    def finish():
        res = obj.finish()
        return res.bytes, res.original_len, res.written_bytes, res.was_truncated

    return obj, (lambda data: obj.write(data)), probe, finish


def _stream_chunker_subject():
    """Uniform surface over ``StreamChunker(16)``; chunks come back from ``push``/``flush``/``finish``."""
    obj = strfence.StreamChunker(16)
    chunks = []
    lock = threading.Lock()

    def write(data):
        # Only the shared list is guarded: the strfence call itself must stay unserialised so
        # the workers really do overlap on one object.
        emitted = obj.push(data, output="bytes")
        with lock:
            chunks.extend(emitted)

    def probe():
        return [obj.max_bytes, obj.borrows_buffer, obj.total_bytes, repr(obj)]

    def finish():
        flushed = obj.flush(output="bytes")
        final = obj.finish(output="bytes")
        with lock:
            chunks.extend(flushed)
            chunks.extend(final)
        return b"".join(chunks), obj.total_bytes, None, None

    return obj, write, probe, finish


def _chunk_writer_subject():
    """Uniform surface over ``ChunkWriter(sink, 16)``; the sink collects the delivered chunks."""
    chunks = []
    lock = threading.Lock()

    class Sink:
        def write(self, data):
            with lock:
                chunks.append(bytes(data))
            return len(data)

    obj = strfence.ChunkWriter(Sink(), 16)

    def probe():
        return [obj.max_bytes, obj.borrows_buffer, obj.total_bytes, obj.closed, repr(obj)]

    def finish():
        obj.finish()
        with lock:
            return b"".join(chunks), obj.total_bytes, None, None

    return obj, (lambda data: obj.write(data)), probe, finish


class TestThreadSafety(unittest.TestCase):
    """One object, one call at a time: PyO3 refuses an overlapping call instead of corrupting state."""

    def test_shared_object_rejects_concurrent_access_and_stays_consistent(self):
        # Deterministic on every build: a sink that blocks inside the writer's own `write`
        # call pins the object's exclusive borrow, so every other call on that object must be
        # refused with the exact PyO3 messages, and the refused calls must change nothing.
        entered = threading.Event()
        release = threading.Event()

        class BlockingSink:
            def __init__(self):
                self.chunks = []

            def write(self, data):
                entered.set()
                release.wait(10)
                self.chunks.append(bytes(data))
                return len(data)

        sink = BlockingSink()
        w = strfence.ChunkWriter(sink, 16)
        outcome = []

        def writer_thread():
            try:
                outcome.append(w.write(b"A" * 32))
            except Exception as exc:  # reported through `outcome`, not threading.excepthook
                outcome.append(exc)

        t = threading.Thread(target=writer_thread, name="strfence-chunk-writer")
        t.start()
        try:
            self.assertTrue(entered.wait(10), "the writer thread never reached the sink")
            for label, call in (("write", lambda: w.write(b"B")), ("flush", lambda: w.flush())):
                with self.subTest(call=label), self.assertRaisesRegex(RuntimeError, "^Already borrowed$"):
                    call()
            for label, call in (("total_bytes", lambda: w.total_bytes), ("repr", lambda: repr(w))):
                with self.subTest(call=label), self.assertRaisesRegex(RuntimeError, "^Already mutably borrowed$"):
                    call()
        finally:
            release.set()
            t.join(10)
        self.assertFalse(t.is_alive())
        self.assertEqual(outcome, [32], "the in-flight write must complete once the sink returns")
        self.assertEqual(w.total_bytes, 32)  # the refused write(b"B") was never counted
        self.assertEqual(w.write(b"caf\xc3"), 4)
        self.assertEqual(w.write(b"\xa9!"), 2)
        w.finish()
        self.assertEqual(b"".join(sink.chunks), b"A" * 32 + b"caf\xc3\xa9!")
        self.assertEqual(w.total_bytes, 38)

    def test_concurrent_access_is_rejected_not_corrupted(self):
        # Seven classes hold buffers that a core chunker or writer borrows: `StreamChunker`,
        # `ChunkWriter`, and the five incremental writers. Each relies on PyO3 admitting one
        # call per object at a time, so hammer one object of each from four threads: every
        # call either succeeds or is refused with the exact PyO3 borrow message, a refused
        # call changes nothing, and the finished output accounts for every accepted byte plus
        # a serial tail. A rejection is never asserted to have happened: on a GIL build the
        # threads may simply take turns.
        thread_count, iterations, block = 4, 32, 16 * 1024
        capacity = 1 << 22  # 4 MiB; 2 MiB of input fits, so nothing truncates
        encoded_readers = ("capacity", "suffix", "written_bytes", "retained_raw_bytes", "original_len", "was_truncated")
        subjects = (
            ("StreamChunker", _stream_chunker_subject),
            ("ChunkWriter", _chunk_writer_subject),
            ("JsonWriter", lambda: _writer_subject(lambda: strfence.json.JsonWriter(capacity), encoded_readers)),
            ("UrlWriter", lambda: _writer_subject(lambda: strfence.url.UrlWriter(capacity), encoded_readers)),
            ("XmlWriter", lambda: _writer_subject(lambda: strfence.xml.XmlWriter(capacity), encoded_readers)),
            ("BoundedWriter", lambda: _writer_subject(
                lambda: strfence.writer.BoundedWriter(capacity, suffix="..."),
                ("capacity", "suffix", "original_len", "was_truncated"),
            )),
            ("CStrWriter", lambda: _writer_subject(
                lambda: strfence.cstr.CStrWriter(capacity, nul_sanitized=True),
                ("capacity", "payload_capacity", "suffix", "written_bytes", "retained_raw_bytes",
                 "original_len", "was_truncated", "had_nul", "nul_sanitized"),
            )),
        )
        letters = [bytes([ord("a") + index]) for index in range(thread_count)]
        tail = "é".encode("utf-8")  # two raw bytes, accepted by every class; each encodes it its own way
        tail_raw = len(tail)
        allowed = {
            ("write", "ok", None),
            ("probe", "ok", None),
            ("write", "RuntimeError", "Already borrowed"),  # a second `&mut self` call
            ("probe", "RuntimeError", "Already mutably borrowed"),  # a `&self` read during one
        }
        for name, make in subjects:
            with self.subTest(cls=name):
                obj, write, probe, finish = make()
                # The expected tail encoding comes from a pristine single-threaded instance.
                _, pristine_write, _, pristine_finish = make()
                pristine_write(tail)
                tail_bytes, pristine_raw, _, _ = pristine_finish()
                self.assertEqual(pristine_raw, tail_raw)

                outcomes = []
                accepted = [0] * thread_count
                lock = threading.Lock()
                barrier = threading.Barrier(thread_count)

                def attempt(label, call):
                    try:
                        call()
                    except Exception as exc:
                        with lock:
                            outcomes.append((label, type(exc).__name__, str(exc)))
                        return False
                    with lock:
                        outcomes.append((label, "ok", None))
                    return True

                def worker(index):
                    try:
                        barrier.wait(120)
                    except Exception as exc:
                        with lock:
                            outcomes.append(("barrier", type(exc).__name__, str(exc)))
                        return
                    payload = letters[index] * block
                    for _ in range(iterations):
                        if attempt("write", lambda: write(payload)):
                            accepted[index] += 1
                        if index % 2 == 0:  # half the threads interleave read-only access
                            attempt("probe", probe)

                threads = [
                    threading.Thread(target=worker, args=(index,), name=f"strfence-{name}-{index}")
                    for index in range(thread_count)
                ]
                for t in threads:
                    t.start()
                for t in threads:
                    t.join(120)
                self.assertFalse(any(t.is_alive() for t in threads), "a worker thread hung")

                # Every call succeeded or was refused with exactly the PyO3 borrow message.
                self.assertTrue(set(outcomes) <= allowed, sorted(set(outcomes) - allowed))
                write(tail)  # serial: every worker has joined
                output, raw, encoded, truncated = finish()
                accepted_bytes = sum(accepted) * block
                self.assertTrue(output.endswith(tail_bytes), "the serial tail must come last")
                body = output[: len(output) - len(tail_bytes)]
                self.assertEqual(len(body), accepted_bytes)
                # The output is a permutation of the accepted letters: a refused call consumed
                # nothing, and an accepted call lost or duplicated nothing.
                for index, letter in enumerate(letters):
                    self.assertEqual(body.count(letter), accepted[index] * block, f"thread {index}")
                self.assertEqual(raw, accepted_bytes + tail_raw)
                if encoded is not None:
                    self.assertEqual(encoded, accepted_bytes + len(tail_bytes))
                    self.assertFalse(truncated)

    def test_threads_sharing_a_markdown_iterator_get_every_chunk_once(self):
        # This iterator borrows text that it holds itself, under the same one-call rule.
        text = "a line of text\n" * 20_000
        chunks = strfence.markdown.chunk_markdown(text, 64)
        barrier = threading.Barrier(4)
        taken, refused = [], set()
        deadline = time.monotonic() + 30  # or an iterator that always refuses would hang the suite

        def drain():
            barrier.wait(30)
            while time.monotonic() < deadline:
                try:
                    taken.append(next(chunks))
                except StopIteration:
                    return
                except RuntimeError as exc:
                    refused.add(str(exc))

        threads = [
            threading.Thread(target=drain, name=f"strfence-markdown-{index}", daemon=True) for index in range(4)
        ]
        for t in threads:
            t.start()
        for t in threads:
            t.join(120)
        self.assertFalse(any(t.is_alive() for t in threads), "a worker thread hung")
        self.assertLessEqual(refused, {"Already borrowed"})
        taken.sort(key=lambda chunk: chunk.start)
        self.assertEqual("".join(chunk.body for chunk in taken), text)


class TestBorrowedChunkerBuffers(unittest.TestCase):
    """`buffer=bytearray(...)` lends caller-managed scratch space to a chunker instead of allocating."""

    PAYLOAD = bytes(range(0x20, 0x7F)) + "café 🦀 a€b 日本語".encode("utf-8") + b"\x00" * 5 + b"end\xe2\x82\xac"

    @staticmethod
    def _drive(chunker, mode):
        out = []
        for i in range(0, len(TestBorrowedChunkerBuffers.PAYLOAD), 3):
            out += chunker.push(TestBorrowedChunkerBuffers.PAYLOAD[i : i + 3], output=mode)
        out += chunker.flush(output=mode)
        out += chunker.finish(output=mode)
        return out, chunker.total_bytes

    def test_borrowed_buffer_matches_the_owned_chunker_in_both_output_modes(self):
        for mode, join in (("str", "".join), ("bytes", b"".join)):
            with self.subTest(mode=mode):
                owned = strfence.StreamChunker(5)
                borrowed = strfence.StreamChunker(5, buffer=bytearray(b"\xff" * 5))
                owned_out, owned_total = self._drive(owned, mode)
                borrowed_out, borrowed_total = self._drive(borrowed, mode)
                self.assertEqual(borrowed_out, owned_out)
                self.assertEqual(borrowed_total, owned_total)
                joined = join(borrowed_out)
                self.assertEqual(joined.encode("utf-8") if isinstance(joined, str) else joined, self.PAYLOAD)
                self.assertTrue(all(len(piece) <= 5 for piece in borrowed_out))
                self.assertFalse(owned.borrows_buffer)
                self.assertTrue(borrowed.borrows_buffer)

    def test_borrowed_buffer_is_zeroed_scratch_that_cannot_be_resized_until_release(self):
        buf = bytearray(b"\xff" * 10)
        chunker = strfence.StreamChunker(4, buffer=buf)
        self.assertEqual((chunker.max_bytes, chunker.borrows_buffer), (4, True))
        # Only the first `max_bytes` bytes are used, and they start out zeroed.
        self.assertEqual(buf, b"\x00" * 4 + b"\xff" * 6)
        chunker.push(b"caf\xc3")
        self.assertNotEqual(bytes(buf[:4]), b"\x00" * 4)
        resizes = (
            lambda: buf.append(0),
            lambda: buf.pop(),
            lambda: buf.clear(),
            lambda: buf.extend(b"x"),
            lambda: buf.insert(0, 0),
            lambda: buf.__delitem__(0),
            lambda: buf.__setitem__(slice(0, 1), b""),
            lambda: buf.__setitem__(slice(0, 0), b"x"),
            lambda: buf.__iadd__(b"x"),
        )
        for resize in resizes:
            with self.subTest(op=resize), self.assertRaises(BufferError):
                resize()
        self.assertEqual(len(buf), 10)
        self.assertEqual(chunker.push(b"\xa9!") + chunker.finish(), ["caf", "\u00e9!"])
        del chunker
        gc.collect()
        buf.append(0)  # released: the bytearray is ordinary again
        self.assertEqual(len(buf), 11)

    def test_borrowed_buffer_must_be_a_bytearray_with_enough_space(self):
        with self.assertRaises(strfence.BufferTooSmallError) as ctx:
            strfence.StreamChunker(4, buffer=bytearray(3))
        self.assertEqual(ctx.exception.provided, 3)
        for bad in (b"abcd", memoryview(bytearray(8)), array.array("B", b"abcd" * 2), 8, "abcd"):
            with self.subTest(buffer=type(bad).__name__), self.assertRaises(TypeError):
                strfence.StreamChunker(4, buffer=bad)
        explicit_default = strfence.StreamChunker(4, buffer=None)
        self.assertFalse(explicit_default.borrows_buffer)
        # The docstring names both conditions that raise it: the chunk-limit one above and
        # the too-short `buffer=` case (which reports the available bytes, not the limit).
        doc = strfence.BufferTooSmallError.__doc__
        self.assertIn("smaller than 4 bytes", doc)
        self.assertIn("shorter than `max_bytes`", doc)

    def test_larger_borrowed_buffer_only_lends_its_prefix(self):
        buf = bytearray(b"\xff" * 64)
        chunker = strfence.StreamChunker(4, buffer=buf)
        self.assertEqual((chunker.max_bytes, len(buf)), (4, 64))
        self.assertEqual(buf, b"\x00" * 4 + b"\xff" * 60)
        self.assertEqual(chunker.push(b"caf\xc3\xa9!") + chunker.finish(), ["caf", "\u00e9!"])
        del chunker
        gc.collect()
        self.assertEqual(len(buf), 64)

    def test_borrowed_chunker_survives_dropping_the_callers_reference_and_recovers(self):
        chunker = strfence.StreamChunker(4, buffer=bytearray(16))
        gc.collect()
        self.assertEqual(chunker.push(b"abc"), [])
        with self.assertRaises(strfence.StrfenceUtf8Error):
            chunker.push(b"\xff")
        self.assertEqual(chunker.recover(), "abc")
        self.assertEqual(chunker.recover(), None)
        self.assertIn("buffer='borrowed'", repr(chunker))

    def test_chunk_writer_accepts_a_borrowed_buffer(self):
        sink = io.BytesIO()
        buf = bytearray(b"\xff" * 8)
        writer = strfence.io.ChunkWriter(sink, max_bytes=8, buffer=buf)
        self.assertTrue(writer.borrows_buffer)
        self.assertEqual(buf, b"\x00" * 8)
        self.assertEqual(writer.write(b"caf\xc3\xa9!"), 6)  # bytes accepted, like a raw io stream
        writer.close()
        self.assertEqual(sink.getvalue(), b"caf\xc3\xa9!")
        with self.assertRaises(BufferError):
            buf.clear()  # still lent until the writer is garbage-collected
        del writer
        gc.collect()
        buf.clear()
        self.assertEqual(buf, b"")
        with self.assertRaises(strfence.BufferTooSmallError):
            strfence.io.ChunkWriter(io.BytesIO(), max_bytes=8, buffer=bytearray(4))
        with self.assertRaises(TypeError):
            strfence.io.ChunkWriter(io.BytesIO(), max_bytes=8, buffer=b"12345678")

    def test_repr_reports_the_buffer_kind_without_payload(self):
        secret = bytearray(b"secret-payload")
        chunker = strfence.StreamChunker(4, buffer=secret)
        self.assertIn("buffer='borrowed'", repr(chunker))
        self.assertNotIn("secret", repr(chunker))
        self.assertIn("buffer='owned'", repr(strfence.StreamChunker(4)))
        writer = strfence.io.ChunkWriter(io.BytesIO(), 8, buffer=bytearray(b"secret-payload"))
        self.assertIn("buffer='borrowed'", repr(writer))
        self.assertNotIn("secret", repr(writer))

    def test_input_aliasing_the_borrowed_scratch_is_refused_without_side_effects(self):
        # The chunker holds the first `max_bytes` bytes as live exclusive scratch, so reading the
        # same memory back as input would alias it. Every overlapping view is refused by address
        # range, including an exact `max_bytes` window: it would take the emit path without
        # copying, yet still alias the live scratch.
        buf = bytearray(16)
        chunker = strfence.StreamChunker(8, buffer=buf)
        for label, data in (
            ("bytearray", buf),
            ("memoryview", memoryview(buf)),
            ("memoryview[1:3]", memoryview(buf)[1:3]),
            ("memoryview[0:8]", memoryview(buf)[0:8]),
        ):
            with self.subTest(view=label), self.assertRaises(BufferError):
                chunker.push(data)
        # Refused before any byte is consumed: nothing is buffered or counted, and the chunker
        # still round-trips the payload to the same single chunk as an owned one.
        self.assertEqual(chunker.total_bytes, 0)
        owned = strfence.StreamChunker(8)
        expected = owned.push(b"caf\xc3\xa9!") + owned.finish()
        self.assertEqual(expected, ["caf\u00e9!"])
        self.assertEqual(chunker.push(b"caf\xc3\xa9!") + chunker.finish(), expected)
        self.assertEqual(chunker.total_bytes, owned.total_bytes)

    def test_views_outside_the_borrowed_scratch_are_ordinary_input(self):
        # Only the first `max_bytes` bytes of a longer loan are scratch, so a disjoint suffix
        # is ordinary input, emitted like an owned chunker's.
        loan = bytearray(b"0123456789abcdef")
        chunker = strfence.StreamChunker(8, buffer=loan)
        self.assertEqual(loan, b"\x00" * 8 + b"89abcdef")
        owned = strfence.StreamChunker(8)
        self.assertEqual(chunker.push(memoryview(loan)[8:16]), owned.push(bytes(loan[8:16])))
        self.assertEqual(chunker.finish(), owned.finish())
        # An owned chunker borrows nothing, so any `bytearray` view is ordinary input.
        other = memoryview(bytearray(b"caf\xc3\xa9!"))
        owned = strfence.StreamChunker(8)
        self.assertEqual(owned.push(other[0:3]) + owned.push(other[3:]) + owned.finish(), ["caf\u00e9!"])
        other.release()

    def test_chunk_writer_refuses_input_aliasing_its_borrowed_scratch(self):
        sink = io.BytesIO()
        buf = bytearray(16)
        writer = strfence.io.ChunkWriter(sink, 8, buffer=buf)
        for label, data in (
            ("bytearray", buf),
            ("memoryview", memoryview(buf)),
            ("memoryview[1:3]", memoryview(buf)[1:3]),
            ("memoryview[0:8]", memoryview(buf)[0:8]),
        ):
            with self.subTest(view=label), self.assertRaises(BufferError):
                writer.write(data)
        # Refused before anything reaches the sink or is counted; later writes still work.
        self.assertEqual(sink.getvalue(), b"")
        self.assertEqual(writer.total_bytes, 0)
        self.assertEqual(writer.write(b"caf\xc3\xa9!"), 6)
        writer.close()
        self.assertEqual(sink.getvalue(), b"caf\xc3\xa9!")

    def test_one_bytearray_cannot_be_lent_twice(self):
        loan = bytearray(16)
        first = strfence.StreamChunker(8, buffer=loan)
        self.assertEqual(first.push(b"hello"), [])
        for name, borrow in (
            ("StreamChunker", lambda: strfence.StreamChunker(8, buffer=loan)),
            ("longer", lambda: strfence.StreamChunker(16, buffer=loan)),
            ("ChunkWriter", lambda: strfence.ChunkWriter(io.BytesIO(), 4, buffer=loan)),
        ):
            with self.subTest(borrower=name), self.assertRaisesRegex(BufferError, "already lent"):
                borrow()
        self.assertEqual(first.push(b" wor") + first.finish(), ["hello wo", "r"])
        # A finished chunker still holds its loan; a collected one does not.
        with self.assertRaises(BufferError):
            strfence.StreamChunker(8, buffer=loan)
        del first
        gc.collect()
        self.assertTrue(strfence.StreamChunker(8, buffer=loan).borrows_buffer)

    def test_lent_scratch_is_not_a_write_destination(self):
        cstr = strfence.cstr
        loan = bytearray(16)
        chunker = strfence.StreamChunker(8, buffer=loan)
        self.assertEqual(chunker.push(b"hello"), [])
        for name, write in (
            ("write_json_into", strfence.json.write_json_into),
            ("write_csv_into", strfence.csv.write_csv_into),
            ("write_url_into", strfence.url.write_url_into),
            ("write_xml_into", strfence.xml.write_xml_into),
            ("write_cstr_prefix", cstr.write_cstr_prefix),
            ("write_cstr_prefix_for_suffix", cstr.write_cstr_prefix_for_suffix),
            ("write_nul_sanitized", cstr.write_nul_sanitized),
        ):
            for source in ("xyz", b"xyz", bytearray(b"xyz")):
                for view in (loan, memoryview(loan)[7:9]):
                    with self.subTest(writer=name, source=type(source).__name__, size=len(view)):
                        with self.assertRaisesRegex(BufferError, "lent to a live chunker"):
                            write(view, source)
            write(memoryview(loan)[8:], "xyz")  # the rest of a longer loan is ordinary memory
        self.assertEqual(chunker.finish(), ["hello"])

    def test_modified_scratch_ends_the_chunker_with_a_buffer_error(self):
        # Only a caller that breaks the contract gets here. The chunker must not emit bytes that
        # are not UTF-8, raise `PanicException`, or carry on after losing text.
        message = "^the lent buffer was modified while the chunker was using it as scratch$"
        for output in ("str", "bytes"):
            for first in ("push", "flush", "finish"):
                loan = bytearray(8)
                chunker = strfence.StreamChunker(8, buffer=loan)
                self.assertEqual(chunker.push(b"hello", output=output), [])
                loan[0] = 0xFF
                calls = {
                    "push": lambda: chunker.push(b"0123456", output=output),
                    "flush": lambda: chunker.flush(output=output),
                    "finish": lambda: chunker.finish(output=output),
                    "recover": lambda: chunker.recover(output=output),
                }
                for name in (first, *calls):
                    with self.subTest(output=output, first=first, call=name):
                        with self.assertRaisesRegex(BufferError, message):
                            calls[name]()
                self.assertIn("state='failed'", repr(chunker))

        # `recover` reads the same scratch after an ordinary UTF-8 failure.
        loan = bytearray(8)
        chunker = strfence.StreamChunker(8, buffer=loan)
        with self.assertRaises(strfence.StrfenceUtf8Error):
            chunker.push(b"hello\xff")
        loan[0] = 0xFF
        with self.assertRaisesRegex(BufferError, message):
            chunker.recover()

        loan = bytearray(8)
        sink = io.BytesIO()
        writer = strfence.ChunkWriter(sink, 8, buffer=loan)
        writer.write(b"hello")
        loan[0] = 0xFF
        for call in (writer.flush, writer.finish, writer.recover, writer.close):
            with self.subTest(call=call.__name__), self.assertRaisesRegex(BufferError, message):
                call()
        self.assertTrue(writer.closed)
        self.assertEqual(sink.getvalue(), b"")

    @unittest.skipIf(sys.version_info < (3, 12), "__buffer__ needs Python 3.12")
    def test_scratch_is_the_memory_a_bytearray_subclass_exports(self):
        # The loan is whatever the export pins. The storage of the subclass instance itself is
        # empty here, so scratch taken from there would be out of bounds.
        exported = bytearray(64)

        class Redirected(bytearray):
            def __buffer__(self, flags):
                return memoryview(exported)

        chunker = strfence.StreamChunker(64, buffer=Redirected())
        self.assertEqual(chunker.push(b"hello"), [])
        self.assertEqual(exported[:5], b"hello")
        self.assertEqual(chunker.finish(), ["hello"])

        class ReadOnly(bytearray):
            def __buffer__(self, flags):
                return memoryview(b"immutable")

        with self.assertRaises(BufferError):
            strfence.StreamChunker(4, buffer=ReadOnly(9))

    @unittest.skipIf(sys.version_info < (3, 12), "__buffer__ needs Python 3.12")
    def test_source_export_that_lends_the_destination_is_noticed(self):
        dst = bytearray(8)

        class Lender:
            def __buffer__(self, flags):
                self.chunker = strfence.StreamChunker(8, buffer=dst)
                self.chunker.push(b"hello")
                return memoryview(b"abc")

        lender = Lender()
        with self.assertRaises(BufferError):
            strfence.json.write_json_into(dst, lender)
        self.assertEqual(lender.chunker.finish(), ["hello"])


@contextlib.contextmanager
def _rewritten(*states):
    """Yields a `bytearray` that another thread keeps overwriting with each of ``states``."""
    buf = bytearray(states[0])
    stop = threading.Event()

    def rewrite():
        while not stop.is_set():
            for state in states:
                buf[:] = state

    thread = threading.Thread(target=rewrite, name="strfence-rewriter")
    thread.start()
    try:
        yield buf
    finally:
        stop.set()
        thread.join(30)


class TestMutableInputs(unittest.TestCase):
    """Inputs another thread can write are copied before they are validated."""

    def _hammer(self, buf, calls, seconds):
        """Runs every call in turn: each must raise `StrfenceUtf8Error` or return valid output."""
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            for name, call in calls:
                try:
                    outputs = call(buf)
                except strfence.StrfenceUtf8Error:
                    continue
                except BaseException as exc:  # a `PanicException` is not an `Exception`
                    self.fail(f"{name} raised {type(exc).__name__}: {exc}")
                for output in outputs:
                    self.assertTrue(output, f"{name} produced an empty chunk")
                    try:
                        output.encode("utf-8") if isinstance(output, str) else output.decode("utf-8")
                    except UnicodeError:
                        self.fail(f"{name} produced invalid output")

    def test_rewriting_an_input_to_malformed_bytes(self):
        size = 4_000_000
        with _rewritten(b"a" * size, b"\x80" * size) as buf:
            self._hammer(
                buf,
                (
                    ("truncate", lambda data: [strfence.truncate(data, 100).text]),
                    # An iterator over text that turned malformed used to yield `b""` for ever.
                    ("chunk", lambda data: itertools.islice(strfence.chunk(data, 64, output="bytes"), 100_000)),
                    ("chunk str", lambda data: itertools.islice(strfence.chunk(data, 4096), 100_000)),
                    (
                        "chunk_markdown",
                        lambda data: [chunk.text for chunk in strfence.markdown.chunk_markdown(data, 100_000)],
                    ),
                ),
                1.0,
            )

    def test_rewriting_an_input_between_valid_texts(self):
        size = 1_200_000
        cap = size // 3 + 1

        def written(write):
            def call(data):
                dst = bytearray(cap)
                return [bytes(write(dst, data).slice(dst))]

            return call

        def finished(make):
            def call(data):
                writer = make()
                writer.write(data)
                result = writer.finish()
                return [result.text, result.bytes]

            return call

        def pushed(output):
            return lambda data: strfence.StreamChunker(4096).push(data, output=output)

        def read_only(call):
            # Read-only is not immutable: the view still shows what the thread writes.
            return lambda data: call(memoryview(data).toreadonly())

        def clamped(data):
            clamper = strfence.StreamClamper(cap)
            clamper.push(data)
            return [clamper.finish().text]

        states = ["a" * size, "é" * (size // 2), "€" * (size // 3), "🦀" * (size // 4)]
        with _rewritten(*(state.encode("utf-8") for state in states)) as buf:
            self._hammer(
                buf,
                (
                    ("clamp_utf16", lambda data: [strfence.utf16.clamp_utf16(data, cap // 2).text]),
                    ("clamp_words", lambda data: [strfence.preview.clamp_words(data, cap).text]),
                    ("truncate_chars", lambda data: [strfence.truncate_chars(data, cap // 2).text]),
                    ("clamp_json", lambda data: [strfence.json.clamp_json(data, cap).text]),
                    ("clamp_markdown", lambda data: [strfence.markdown.clamp_markdown(data, cap).text]),
                    ("write_json_into", written(strfence.json.write_json_into)),
                    ("write_cstr_prefix", written(strfence.cstr.write_cstr_prefix)),
                    ("JsonWriter", finished(lambda: strfence.json.JsonWriter(cap))),
                    ("BoundedWriter", finished(lambda: strfence.writer.BoundedWriter(cap, "..."))),
                    ("write_json_into read-only", read_only(written(strfence.json.write_json_into))),
                    ("BoundedWriter read-only", read_only(finished(lambda: strfence.writer.BoundedWriter(size)))),
                    ("StreamChunker str", pushed("str")),
                    ("StreamChunker bytes", pushed("bytes")),
                    ("StreamClamper", clamped),
                ),
                1.5,
            )

    def test_rewriting_lent_scratch(self):
        def drive(loan, pushes, output):
            chunker = strfence.StreamChunker(len(loan), buffer=loan)
            chunks = []
            try:
                for data in pushes:
                    chunks += chunker.push(data, output=output)
                chunks += chunker.finish(output=output)
            except BufferError:
                pass
            except BaseException as exc:  # a `PanicException` is not an `Exception`
                self.fail(f"{type(exc).__name__}: {exc}")
            else:
                # Whatever the scratch turned into, a stream that ends well has lost no byte.
                emitted = sum(len(chunk.encode("utf-8") if output == "str" else chunk) for chunk in chunks)
                self.assertEqual(emitted, sum(map(len, pushes)))
            for chunk in chunks:
                try:
                    chunk.encode("utf-8") if output == "str" else chunk.decode("utf-8")
                except UnicodeError:
                    self.fail("the chunker emitted invalid output")

        size = 1 << 17
        cases = (
            # Small chunks: the scratch turns malformed before the chunker reads it back.
            ((b"a" * 64, b"\x80" * 64, "é".encode("utf-8") * 32), ["aé€🦀".encode("utf-8") * 20]),
            # A large chunk that is mostly valid: it turns malformed after the chunker checked it.
            ((b"a" * size,) * 12 + (b"\x80" * size,), [b"ab", b"c" * size]),
        )
        for states, pushes in cases:
            with self.subTest(size=len(states[0])), _rewritten(*states) as loan:
                deadline = time.monotonic() + 1.0
                while time.monotonic() < deadline:
                    for output in ("str", "bytes"):
                        drive(loan, pushes, output)  # returning drops the chunker and its loan

    def test_every_input_type_gives_the_same_result_as_bytes(self):
        # A mutable input is validated from a private copy that can stop shortly after the cap,
        # and only the start of a long `str` is encoded. So sweep the caps around where the
        # copy, its blocks and the input end.
        block = 16 * 1024
        cstr = strfence.cstr
        clamps = (
            ("truncate", lambda data, cap: strfence.truncate(data, cap)),
            ("truncate_for_suffix", lambda data, cap: strfence.truncate_for_suffix(data, cap, 3)),
            ("truncate_chars", lambda data, cap: strfence.truncate_chars(data, cap // 4)),
            ("truncate_chars_for_suffix", lambda data, cap: strfence.truncate_chars_for_suffix(data, cap // 4, 3)),
            ("clamp_lines", lambda data, cap: strfence.preview.clamp_lines(data, cap)),
            ("clamp_lines_for_suffix", lambda data, cap: strfence.preview.clamp_lines_for_suffix(data, cap, 3)),
            ("clamp_max_lines", lambda data, cap: strfence.preview.clamp_max_lines(data, cap, cap)),
            (
                "clamp_max_lines_for_suffix",
                lambda data, cap: strfence.preview.clamp_max_lines_for_suffix(data, cap, cap, 3),
            ),
            ("clamp_words", lambda data, cap: strfence.preview.clamp_words(data, cap)),
            ("clamp_words_for_suffix", lambda data, cap: strfence.preview.clamp_words_for_suffix(data, cap, 3)),
            ("clamp_utf16", lambda data, cap: strfence.utf16.clamp_utf16(data, cap // 3)),
            ("clamp_utf16_for_suffix", lambda data, cap: strfence.utf16.clamp_utf16_for_suffix(data, cap // 3, 3)),
            ("clamp_json", lambda data, cap: strfence.json.clamp_json(data, cap)),
            ("clamp_json_for_suffix", lambda data, cap: strfence.json.clamp_json_for_suffix(data, cap, 3)),
            ("clamp_csv", lambda data, cap: strfence.csv.clamp_csv(data, cap)),
            ("clamp_csv_for_suffix", lambda data, cap: strfence.csv.clamp_csv_for_suffix(data, cap, 3)),
            ("clamp_url", lambda data, cap: strfence.url.clamp_url(data, cap)),
            ("clamp_url_for_suffix", lambda data, cap: strfence.url.clamp_url_for_suffix(data, cap, 3)),
            ("clamp_xml", lambda data, cap: strfence.xml.clamp_xml(data, cap)),
            ("clamp_xml_for_suffix", lambda data, cap: strfence.xml.clamp_xml_for_suffix(data, cap, 3)),
            ("clamp_markdown", lambda data, cap: strfence.markdown.clamp_markdown(data, cap)),
            (
                "clamp_markdown_for_suffix",  # with a suffix longer than what a copy keeps past the cap
                lambda data, cap: strfence.markdown.clamp_markdown_for_suffix(data, cap, 20),
            ),
            ("clamp_until_nul", lambda data, cap: cstr.clamp_until_nul(data, cap)),
            ("clamp_until_nul_plan", lambda data, cap: cstr.clamp_until_nul_plan(data, cap)),
            ("clamp_until_nul_for_suffix", lambda data, cap: cstr.clamp_until_nul_for_suffix(data, cap, 3)),
            ("clamp_nul_sanitized", lambda data, cap: cstr.clamp_nul_sanitized(data, cap)),
            ("clamp_nul_sanitized_for_suffix", lambda data, cap: cstr.clamp_nul_sanitized_for_suffix(data, cap, 3)),
        )
        writes = (
            ("write_json_into", strfence.json.write_json_into),
            ("write_csv_into", strfence.csv.write_csv_into),
            ("write_url_into", strfence.url.write_url_into),
            ("write_xml_into", strfence.xml.write_xml_into),
            ("write_cstr_prefix", cstr.write_cstr_prefix),
            ("write_cstr_prefix_for_suffix", lambda dst, data: cstr.write_cstr_prefix_for_suffix(dst, data, "...")),
            ("write_nul_sanitized", cstr.write_nul_sanitized),
        )

        def outcome(call, *args):
            try:
                return call(*args)
            except strfence.StrfenceUtf8Error as exc:
                return (exc.valid_up_to, exc.error_len)

        def written(write, cap, data):
            dst = bytearray(cap)
            return (outcome(write, dst, data), dst)

        size = 2 * block + 100
        inputs = [
            (unit * (size // len(unit.encode("utf-8")) + 1)).encode("utf-8")
            for unit in ("a", "é", "€", "🦀", "ab c\r\n", "x€ \n", '"<é,\n', "é\n```\nx\n```\n\n<!---->", "`", "~~~\n")
        ]
        inputs.append(b"```\n" + b"code\n" * (size // 5))
        inputs.append(b"a" * block + b"\x00" + b"b" * (size - block))
        inputs += [b"a" * at + b"\xe2\x82" + b"b" * (size - at) for at in (block - 1, 2 * block - 1)]
        inputs += [b"a" * size + last.encode("utf-8") for last in ("é", "€", "🦀")]
        inputs.append(b"a" * size + b"\xf0\x9f")
        inputs.append(b"a" * (block + 100))  # less than a block is left after the first copy
        caps = [0, 1, 7, 100, block - 9, block - 8, block - 7, block - 1, block, block + 1, size, 2 * size]
        for index, raw in enumerate(inputs):
            others = [bytearray(raw), memoryview(raw), memoryview(bytearray(raw)).toreadonly()]
            with contextlib.suppress(UnicodeDecodeError):
                others.append(raw.decode("utf-8"))
            for cap in caps:
                for name, clamp in clamps:
                    expected = outcome(clamp, raw, cap)
                    for data in others:
                        if outcome(clamp, data, cap) != expected:  # one assertion per pair is slow
                            self.fail(f"{name} differs: input {index}, cap {cap}, {type(data).__name__}")
                for name, write in writes:
                    expected = written(write, cap, raw)
                    for data in others:
                        if written(write, cap, data) != expected:
                            self.fail(f"{name} differs: input {index}, dst {cap}, {type(data).__name__}")


class _ShortReads:
    """Returns at most `size` bytes per call, like a pipe, and records what it was asked for."""

    def __init__(self, payload, size):
        self.payload, self.size, self.asked = payload, size, []

    def read(self, n):
        self.asked.append(n)
        take = min(n, self.size)
        out, self.payload = self.payload[:take], self.payload[take:]
        return out


class TestReaders(unittest.TestCase):
    ENTRY_POINTS = (
        ("clamp_reader", lambda reader, limit: strfence.io.clamp_reader(reader, 64, limit).text),
        ("read_utf8_stream", lambda reader, limit: strfence.io.read_utf8_stream(reader, limit)),
        ("lossy", lambda reader, limit: strfence.io.read_utf8_stream(reader, limit, errors="replace")),
    )

    def test_ceiling_and_cap_hold_across_short_reads(self):
        text = "日本語 abc é\U0001f980"
        payload = text.encode("utf-8")
        for size, limit in itertools.product((1, 2, 3, 5, len(payload)), range(len(payload) + 2)):
            for name, read in self.ENTRY_POINTS:
                reader = _ShortReads(payload, size)
                with self.subTest(entry=name, size=size, limit=limit):
                    if limit >= len(payload):
                        self.assertEqual(read(reader, limit), text)
                        continue
                    with self.assertRaises(strfence.InputLimitExceededError):
                        read(reader, limit)
                    # The stream is given up one byte past the ceiling, which is all it was asked for.
                    self.assertEqual(len(payload) - len(reader.payload), limit + 1)
                    self.assertEqual(reader.asked[0], limit + 1)
            with self.subTest(size=size, cap=limit):
                result = strfence.io.clamp_reader(_ShortReads(payload, size), limit)
                self.assertEqual(result.text, strfence.truncate(payload, limit).text)
                self.assertEqual(result.original_len, len(payload))

    def test_ceiling_is_checked_before_validation(self):
        for name, read in self.ENTRY_POINTS[:2]:
            with self.subTest(name):
                with self.assertRaises(strfence.InputLimitExceededError):
                    read(_ShortReads(b"a\xffb", 3), 2)  # one read holds the bad byte and the excess
                with self.assertRaises(strfence.StrfenceUtf8Error):
                    read(_ShortReads(b"a\xffb", 1), 2)  # the bad byte arrives within the ceiling

    def test_reader_exceptions_propagate(self):
        class Failing:
            def __init__(self, *steps):
                self.steps = [*steps, b""]

            def read(self, n):
                step = self.steps.pop(0)
                if isinstance(step, Exception):
                    raise step
                return step

        released = memoryview(b"abc")
        released.release()
        for name, read in self.ENTRY_POINTS:
            with self.subTest(name):
                with self.assertRaisesRegex(OSError, "^disk failure$"):
                    read(Failing(OSError("disk failure")), 8)
                with self.assertRaisesRegex(ValueError, "released memoryview"):
                    read(Failing(released), 8)
                with self.assertRaisesRegex(TypeError, r"^reader must have a read\(\) method$"):
                    read(object(), 8)


class TestGil(unittest.TestCase):
    def test_every_scan_releases_the_gil(self):
        # A waiting thread may ask for the GIL only after the switch interval. With a very long
        # one it runs only if strfence gives the GIL up by itself. Every call here spends nearly
        # all its time scanning, so the waiter gets in as soon as the system schedules it.
        text = "é" * 1_000_000
        raw = text.encode("utf-8")
        dst = bytearray(len(raw))

        class Reader:
            def __init__(self):
                self.chunks = [raw, b""]

            def read(self, n):
                return self.chunks.pop(0)

        calls = {
            "clamp_reader": lambda: strfence.io.clamp_reader(Reader(), 8),
            "Utf8StreamValidator.push": lambda: strfence.Utf8StreamValidator().push(raw),
        }
        for data in (text, raw, bytearray(raw)):
            for name, call in (
                ("truncate_chars", lambda data=data: strfence.truncate_chars(data, len(text) - 1)),
                ("utf16_len", lambda data=data: strfence.utf16.utf16_len(data)),
                ("chunk", lambda data=data: strfence.chunk(data, 3)),
                ("truncate", lambda data=data: strfence.truncate(data, 8)),
                ("chunk_markdown", lambda data=data: strfence.markdown.chunk_markdown(data, 64)),
                ("write_json_into", lambda data=data: strfence.json.write_json_into(dst, data)),
                ("JsonWriter.write", lambda data=data: strfence.json.JsonWriter(len(raw)).write(data)),
            ):
                calls[f"{name}({type(data).__name__})"] = call
        interval = sys.getswitchinterval()
        for name, call in calls.items():
            gate, ran = threading.Lock(), threading.Event()
            gate.acquire()
            waiter = threading.Thread(target=lambda: (gate.acquire(), ran.set()))
            waiter.start()
            sys.setswitchinterval(600)
            try:
                gate.release()
                deadline = time.monotonic() + 30
                while not ran.is_set() and time.monotonic() < deadline:
                    call()
                released = ran.is_set()
            finally:
                sys.setswitchinterval(interval)
                waiter.join()
            self.assertTrue(released, f"no other thread ran during {name}")

    @unittest.skipUnless(sysconfig.get_config_var("Py_GIL_DISABLED"), "needs a free-threaded build")
    def test_importing_strfence_leaves_the_gil_disabled(self):
        self.assertFalse(sys._is_gil_enabled())


def _attributes(obj):
    return {n: getattr(obj, n) for n in dir(obj) if not n.startswith("_") and not callable(getattr(obj, n))}


def _sample_results():
    """Results of all 18 types for inputs that differ in one attribute here and another there."""
    cstr, json, csv, url, xml = strfence.cstr, strfence.json, strfence.csv, strfence.url, strfence.xml

    def into(write, *args):
        return lambda text, cap: write(bytearray(cap), text, *args)

    def finished(make, suffix):
        def call(text, cap):
            handle = make(cap, suffix=suffix)
            if make is strfence.StreamClamper:
                handle.push(text.encode("utf-8"))
            else:
                handle.write(text)
            return handle.finish()

        return call

    calls = [
        strfence.truncate, json.clamp_json, xml.clamp_xml, csv.clamp_csv, url.clamp_url, strfence.utf16.clamp_utf16,
        cstr.clamp_until_nul_plan, cstr.clamp_nul_sanitized, strfence.markdown.clamp_markdown,
        into(json.write_json_into), into(csv.write_csv_into), into(url.write_url_into), into(cstr.write_cstr_prefix),
        into(cstr.write_nul_sanitized, True), into(cstr.write_nul_sanitized, False),
        lambda text, cap: strfence.io.clamp_reader(io.BytesIO(text.encode("utf-8")), cap),
    ]
    for suffix in ("", "..", "..."):
        calls.append(into(cstr.write_cstr_prefix_for_suffix, suffix))
        for make in (json.JsonWriter, strfence.writer.BoundedWriter, cstr.CStrWriter, strfence.StreamClamper):
            calls.append(finished(make, suffix))
    results = collections.defaultdict(list)
    texts = ("ab", "abcd", "xbcd", "ab,d", 'ab"d', "ab d", "ab\0d", "a\0\0d", "\0\0abcd", "\0abcde", "a.xyz", "é€\U0001f980")
    for call, cap in itertools.product(calls, range(10)):
        for text in texts:
            result = call(text, cap)
            results[type(result)].append((result, _attributes(result)))
    for text, limit in itertools.product(("ab\nab\n", "xy\nab\n", "```\nab\ncd\nef\n```\n"), range(12, 18)):
        for chunk in strfence.markdown.chunk_markdown(text, limit):
            results[type(chunk)].append((chunk, _attributes(chunk)))
    return results


class TestResults(unittest.TestCase):
    def test_equal_exactly_when_every_attribute_is(self):
        results = _sample_results()
        self.assertEqual(len(results), 18)
        for kind, rows in results.items():
            for (a, left), (b, right) in itertools.combinations(rows, 2):
                if (a == b) != (left == right):  # one assertion per pair is slow
                    self.fail(f"{kind.__name__}: {a!r} == {b!r} is {a == b}: {left} {right}")

    def check_repr(self, obj, **unnamed):
        """Every `name=value` in the repr is what that attribute holds."""
        text = repr(obj)
        name, _, pairs = text.rstrip(")").partition("(")
        self.assertEqual(name, type(obj).__name__)
        for key, _, value in (pair.partition("=") for pair in pairs.split(", ")):
            self.assertEqual(value, repr(unnamed[key] if key in unnamed else getattr(obj, key)), text)

    def test_repr_reports_the_attributes(self):
        for rows in _sample_results().values():
            for result, attributes in rows:
                self.check_repr(result, retained_bytes=len(attributes.get("text", "").encode("utf-8")))
        cstr = strfence.cstr
        for writer in (
            strfence.json.JsonWriter(11), strfence.url.UrlWriter(9), strfence.xml.XmlWriter(11),
            strfence.writer.BoundedWriter(5), cstr.CStrWriter(9, True), cstr.CStrWriter(64, True), cstr.CStrWriter(9),
        ):
            self.check_repr(writer)
            writer.write('a"\0bcdefgh')
            self.check_repr(writer)
            writer.finish()
            self.check_repr(writer)

    def test_repr_of_stream_handles_follows_their_state(self):
        for data in ("abcdef", b"abcdef", bytearray(b"abcdef")):
            for output, name in (("str", "ChunkIterator"), ("bytes", "BytesChunkIterator")):
                chunks = strfence.chunk(data, 4, output=output)
                next(chunks)
                self.assertEqual(repr(chunks), name + "(remaining_bytes=2, limit=4)")
        clamper = strfence.StreamClamper(5)
        clamper.push(b"abc")
        self.check_repr(clamper, state="open", buffered_bytes=3)
        for make, unnamed in (
            (strfence.Utf8StreamValidator, {}),
            (lambda: strfence.StreamClamper(2), {"buffered_bytes": 2}),
            (lambda: strfence.StreamChunker(4), {"buffer": "owned"}),
        ):
            handles = {state: make() for state in ("open", "finished", "failed", "cut")}
            for handle in handles.values():
                handle.push(b"abc")
            handles["finished"].finish()
            with self.assertRaises(strfence.StrfenceUtf8Error):
                handles["failed"].push(b"\xff")
            handles["cut"].push(b"\xe2")
            with self.assertRaises(strfence.StrfenceUtf8Error):
                handles["cut"].finish()
            for state, handle in handles.items():
                with self.subTest(type(handle).__name__, state=state):
                    self.check_repr(handle, state="failed" if state == "cut" else state, **unnamed)


class TestEndedStreams(unittest.TestCase):
    def test_closed_writer_refuses_every_call(self):
        for end in ("finish", "close"):
            sink = io.BytesIO()
            writer = strfence.ChunkWriter(sink, 4)
            writer.write(b"abcdef")
            getattr(writer, end)()
            for call, args in ((writer.write, (b"x",)), (writer.flush, ()), (writer.finish, ())):
                with self.subTest(end=end, call=call.__name__):
                    with self.assertRaisesRegex(ValueError, r"^I/O operation on closed file\.$") as ctx:
                        call(*args)
                    self.assertIs(type(ctx.exception), ValueError)
            self.assertEqual((sink.getvalue(), writer.total_bytes), (b"abcdef", 6))

    def test_sink_error_outlives_close_and_leaves_nothing_to_recover(self):
        class Full:
            def __init__(self):
                self.offered = []

            def write(self, data):
                self.offered.append(data)
                raise OSError("disk full")

        # The second input also ends in a malformed byte, so the chunker holds text that follows
        # the chunk the sink refused: recovering only that would hide the loss.
        for data in (b"abcdefghij", b"abcdefghij\xff"):
            sink = Full()
            writer = strfence.ChunkWriter(sink, 8)
            for call, args in (
                (writer.write, (data,)), (writer.close, ()), (writer.write, (b"x",)), (writer.flush, ()), (writer.finish, ()),
            ):
                with self.subTest(data=data, call=call.__name__), self.assertRaisesRegex(OSError, "^disk full$"):
                    call(*args)
            self.assertTrue(writer.closed)
            self.assertIsNone(writer.recover())
            self.assertEqual([(type(chunk), chunk) for chunk in sink.offered], [(bytes, b"abcdefgh")])

    def test_bookkeeping_after_a_utf8_failure(self):
        sink = io.BytesIO()
        writer, chunker = strfence.ChunkWriter(sink, 8), strfence.StreamChunker(8)
        for stream, feed in ((writer, writer.write), (chunker, chunker.push)):
            for data in (b"abcdefghij\xff", b"x"):
                with self.subTest(type(stream).__name__, data=data):
                    with self.assertRaises(strfence.StrfenceUtf8Error):
                        feed(data)
                    self.assertEqual(stream.total_bytes, 10)  # the valid bytes before the failure
                    self.assertIn("state='failed'", repr(stream))
        self.assertEqual((sink.getvalue(), writer.recover(), writer.recover()), (b"abcdefgh", "ij", None))

    def test_finish_is_final(self):
        for make in (strfence.Utf8StreamValidator, lambda: strfence.StreamClamper(8), lambda: strfence.StreamChunker(8)):
            for tail, state, error in ((b"", "finished", strfence.StreamFinishedError), (b"\xe2\x82", "failed", strfence.StrfenceUtf8Error)):
                handle = make()
                handle.push(b"ab" + tail)
                with contextlib.suppress(strfence.StrfenceUtf8Error):
                    handle.finish()
                # Not even the byte that was missing is taken any more.
                for call in (lambda: handle.push(b"\xac"), handle.finish):
                    with self.subTest(type(handle).__name__, state=state):
                        with self.assertRaises(error):
                            call()
                        self.assertEqual(handle.total_bytes, 2 + len(tail))
                        self.assertIn(f"state='{state}'", repr(handle))

    def test_empty_pushes_into_a_full_clamper(self):
        for cap, text in ((0, ""), (2, "ab")):
            clamper = strfence.StreamClamper(cap)
            for data in (b"", b"ab", b"", b"c", b""):
                clamper.push(data)
            result = clamper.finish()
            with self.subTest(cap=cap):
                self.assertEqual((result.text, result.original_len, result.was_truncated), (text, 3, True))


class TestLongStrings(unittest.TestCase):
    """Only the start of a long non-ASCII `str` is encoded. The rest is measured and checked."""

    # CPython stores their characters in one, two and four bytes each. They include the first and
    # the last character of each UTF-8 length.
    TEXTS = ("a\x7f\x80é" * 1000, "a\x7f\x80\u07ff\u0800\uffff" * 1000, "a\u07ff\uffff\U00010000\U0010ffff" * 1000)
    CALLS = (lambda text: strfence.truncate(text, 256), lambda text: strfence.json.write_json_into(bytearray(256), text))

    def test_the_whole_length_is_reported(self):
        cuts = (
            strfence.truncate,
            strfence.truncate_chars,
            lambda data, cap: strfence.truncate_for_suffix(data, cap, 3),
            lambda data, cap: strfence.truncate_chars_for_suffix(data, cap, 3),
        )
        # `str` methods tell about an ASCII string of 1,024 characters and more what it is.
        for text in (*self.TEXTS, "a" * 1023, "a" * 1024, "a" * 1023 + "é", "é€🦀"):
            raw = text.encode("utf-8")
            sizes = (0, 1, 2, 3, 7, 255, 256, 1023, 1024, 1025, len(text) - 1, len(text), len(raw) - 1, len(raw))
            for cut, cap in itertools.product(cuts, (*sizes, sys.maxsize)):
                self.assertEqual(cut(text, cap), cut(raw, cap))
        # More extra bytes than a 16-bit sum can hold.
        self.assertEqual(strfence.truncate("\U0010ffff" * 30_000, 8).original_len, 120_000)

    def test_the_string_does_not_grow(self):
        for text in self.TEXTS:
            text += "x"  # a new object, without the UTF-8 that other calls leave behind
            size = sys.getsizeof(text)
            for call in self.CALLS:
                call(text)
            self.assertEqual(sys.getsizeof(text), size)

    def test_an_ascii_string_is_not_scanned(self):
        def fastest(text):
            times = []
            for _ in range(200):
                start = time.perf_counter()
                strfence.truncate(text, 16)
                times.append(time.perf_counter() - start)
            return min(times)

        # Scanning the longer one would take a thousand times as long.
        self.assertLess(fastest("a" * 10_000_000), 50 * fastest("a" * 10_000))

    def test_surrogates_are_found_anywhere(self):
        for text, at in itertools.product(self.TEXTS, (0, 90, 255, 256, 264, 265, 300, 3999)):
            broken = text[:at] + "\ud800" + text[at + 1 :]
            with self.assertRaises(UnicodeEncodeError) as expected:
                broken.encode("utf-8")
            for call in self.CALLS:
                with self.assertRaises(UnicodeEncodeError) as ctx:
                    call(broken)
                self.assertEqual((ctx.exception.start, ctx.exception.end), (at, expected.exception.end))

    def test_a_subclass_cannot_misreport_its_length(self):
        class Text(str):
            def __len__(self):
                return len(str.encode(self))

            def isascii(self):
                return True

        for text in self.TEXTS:
            for call in (*self.CALLS, strfence.utf16.utf16_len):
                self.assertEqual(call(Text(text)), call(text))


class TestEdges(unittest.TestCase):
    def test_slice_refuses_a_short_buffer_of_any_type(self):
        result = strfence.truncate(b"abcdef", 4)
        for buf in (b"abc", bytearray(b"abc"), memoryview(b"abcdef")[:3]):
            with self.subTest(type(buf).__name__):
                with self.assertRaisesRegex(ValueError, "^buffer length 3 is smaller than slice end 4$"):
                    result.slice(buf)
        self.assertEqual(result.slice(bytearray(b"abcd")), b"abcd")

    def test_surrogate_error_spans_what_cpython_reports(self):
        text = "ab\ud800\udfffc"
        with self.assertRaises(UnicodeEncodeError) as expected:
            text.encode("utf-8")
        with self.assertRaises(UnicodeEncodeError) as ctx:
            strfence.truncate(text, 4)
        self.assertEqual((ctx.exception.start, ctx.exception.end), (expected.exception.start, expected.exception.end))
        self.assertEqual((ctx.exception.start, ctx.exception.end), (2, 4))

    def test_empty_views_of_lent_scratch_are_ordinary(self):
        loan = bytearray(8)
        chunker = strfence.StreamChunker(8, buffer=loan)
        self.assertEqual(chunker.push(b"hello"), [])
        for at in (0, 3, 8):  # an empty view shares no byte with the scratch, wherever it points
            empty = memoryview(loan)[at:at]
            with self.subTest(at=at):
                self.assertEqual(chunker.push(empty), [])
                self.assertEqual(strfence.json.write_json_into(empty, "abc").written_bytes, 0)
        self.assertEqual(chunker.finish(), ["hello"])

    def test_capacities_no_allocator_can_serve(self):
        writers = (
            strfence.json.JsonWriter, strfence.url.UrlWriter, strfence.xml.XmlWriter, strfence.writer.BoundedWriter,
            strfence.cstr.CStrWriter,
        )
        for make in (*writers, strfence.StreamChunker, lambda size: strfence.ChunkWriter(io.BytesIO(), size)):
            with self.assertRaises(MemoryError):
                make(sys.maxsize)
        for make in writers:
            with self.assertRaises(OverflowError):
                make(sys.maxsize + 1)

    def test_modified_scratch_writes_nothing_to_stderr(self):
        # The core panics when lent scratch is no longer UTF-8. That becomes a `BufferError`; the
        # panic message must not reach the program's stderr. Nor may the import warn on 3.14t.
        code = (
            "import sys; sys.path.insert(0, sys.argv[1]); import strfence\n"
            "loan = bytearray(8); chunker = strfence.StreamChunker(8, buffer=loan)\n"
            "chunker.push(b'hello'); loan[0] = 0xFF\n"
            "try: chunker.flush()\n"
            "except BufferError: print('refused')\n"
        )
        package = str(Path(strfence.__file__).parents[1])
        out = subprocess.run([sys.executable, "-B", "-c", code, package], stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=120)
        self.assertEqual((out.returncode, out.stdout.split(), out.stderr), (0, [b"refused"], b""))


if __name__ == "__main__":
    unittest.main()
