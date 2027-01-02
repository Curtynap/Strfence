"""Shared cross-language test vectors (``tests/support/strfence-vectors.tsv``).

Every record of the golden file is driven through the installed ``strfence``
package and compared against the parsed golden only, never against freshly
computed core output, so the binding is checked against the same known outputs
as the Rust core (``tests/vectors.rs``) and the C ABI
(``bindings/c/tests/vectors_ffi.rs``). The file is located relative to this
module, never the working directory: ``dev/verify_wheel.py`` runs the suite
from a temporary root with ``-I``. The schema is the file's leading ``#`` block.

``bytes`` and ``str`` reach the core through different paths of the binding, so
each record runs once per type its op takes. A run rebuilds the whole outcome of
the record, which has to equal what the file holds: a parameter, field, step or
detail this consumer does not know fails instead of going unseen.
"""

import sys
import unittest
from pathlib import Path
from unittest import mock

import strfence
import strfence.csv
import strfence.cstr
import strfence.hygiene
import strfence.json
import strfence.markdown
import strfence.preview
import strfence.url
import strfence.utf16
import strfence.writer
import strfence.xml


GOLDEN = Path(__file__).resolve().parents[3] / "tests" / "support" / "strfence-vectors.tsv"

# The exceptions the binding raises -> the status vocabulary, which adds ``OK``.
STATUS = {
    strfence.StrfenceUtf8Error: "INVALID_UTF8",
    strfence.ZeroLimitError: "ZERO_LIMIT",
    strfence.CharacterTooWideError: "CHARACTER_TOO_WIDE",
    strfence.BufferTooSmallError: "BUFFER_TOO_SMALL",
    strfence.StreamFinishedError: "STREAM_FINISHED",
    strfence.LimitTooSmallError: "LIMIT_TOO_SMALL",
}

# The byte every destination is prefilled with, so a zero can only be a terminator.
FILL = 0xAA

USIZE_MAX = 2 * sys.maxsize + 1


def unhex(text):
    return b"" if text == "-" else bytes.fromhex(text)


def parse_pairs(text):
    """Parses ``-`` or comma-separated ``key=value`` pairs into an ordered dict."""
    if text in ("", "-"):
        return {}
    pairs = {}
    for item in text.split(","):
        key, _, value = item.partition("=")
        assert key not in pairs, "listed twice: %s" % item
        pairs[key] = value
    return pairs


def parse_step_results(text):
    """Parses ``[a|b]>[ok]>[err]`` into one list of items per step.

    An item is ``"ok"``, ``"err"`` or a ``bytes`` chunk.
    """
    results = []
    for bracketed in text.split(">"):
        assert bracketed.startswith("[") and bracketed.endswith("]"), bracketed
        inner = bracketed[1:-1]
        results.append([] if not inner else [unhex(item) if item not in ("ok", "err") else item for item in inner.split("|")])
    return results


def parse(text):
    """Parses the golden file into one dict per record, as many as its header states."""
    records = []
    stated = [line for line in text.splitlines() if line.startswith("# records: ")]
    for line in text.splitlines():
        if not line or line.startswith("#"):
            continue
        op, input_hex, params, steps, expected, status, detail = line.split("\t")
        fields = {}
        if expected.startswith("["):
            step_results, _, expected = expected.partition(";")
            fields["steps"] = parse_step_results(step_results)
        for item in expected.split(";") if expected not in ("", "-") else []:
            key, _, value = item.partition("=")
            assert key not in fields, "listed twice: %s" % item
            items = [] if value == "-" else value.split("|")
            if key in ("text", "body", "char"):
                fields[key] = unhex(value)
            elif key in ("chunks", "bodies"):
                fields[key] = [unhex(item) for item in items]
            elif key in ("reopens", "closes"):
                fields[key] = [{"true": True, "false": False}[item] for item in items]
            elif value in ("true", "false"):
                fields[key] = value == "true"
            else:
                fields[key] = int(value)
        records.append(
            {
                "op": op,
                "input": unhex(input_hex),
                "params": parse_pairs(params),
                "steps": [] if steps == "-" else steps.split(","),
                "fields": fields,
                "status": status,
                "detail": detail,
            }
        )
    assert stated == ["# records: %d" % len(records)], "the file states %s but holds %d" % (stated, len(records))
    return records


class Params:
    """The ``params`` cell of one run, which remembers the keys nobody has read yet."""

    def __init__(self, cell):
        self.cell = cell
        self.unread = set(cell)

    def raw(self, key):
        self.unread.discard(key)
        return self.cell[key]

    def size(self, key):
        value = self.raw(key)
        return USIZE_MAX if value == "max" else int(value)

    def flag(self, key):
        return {"true": True, "false": False}[self.raw(key)]

    def suffix(self):
        """The ``suffix`` argument, which is left out for a record without ``suffix_hex``."""
        if "suffix_hex" not in self.cell:
            return {}
        return {"suffix": unhex(self.raw("suffix_hex")).decode("utf-8")}


def attributes(obj):
    """Every non-callable public attribute of a result object."""
    observed = {}
    for name in dir(obj):
        if name.startswith("_"):
            continue
        value = getattr(obj, name)
        if not callable(value):
            observed[name] = value
    return observed


def failure(exc):
    """The ``status`` and ``detail`` cells of an exception."""
    status = STATUS[type(exc)]
    if status == "INVALID_UTF8":
        incomplete = "true" if exc.error_len is None else "false"
        return status, "%d,%d,%s" % (exc.valid_up_to, exc.error_len or 0, incomplete)
    if status in ("CHARACTER_TOO_WIDE", "LIMIT_TOO_SMALL"):
        return status, "%d,%d,%d" % (exc.offset, exc.required, exc.limit)
    if status == "BUFFER_TOO_SMALL":
        return status, "%d" % exc.provided
    return status, "-"


# Single-call ops that return a result object: op -> callable(data, size).
RESULT_CALLS = {
    "truncate_utf8": lambda d, p: strfence.truncate(d, p("max_bytes")),
    "clamp_utf8_for_suffix": lambda d, p: strfence.truncate_for_suffix(d, p("max_bytes"), p("suffix_bytes")),
    "truncate_str": lambda d, p: strfence.truncate(d, p("max_bytes")),
    "clamp_str_for_suffix": lambda d, p: strfence.truncate_for_suffix(d, p("max_bytes"), p("suffix_bytes")),
    "clamp_str_chars": lambda d, p: strfence.truncate_chars(d, p("max_chars")),
    "clamp_str_chars_for_suffix": lambda d, p: strfence.truncate_chars_for_suffix(d, p("max_chars"), p("suffix_chars")),
    "clamp_utf8_chars": lambda d, p: strfence.truncate_chars(d, p("max_chars")),
    "clamp_utf8_chars_for_suffix": lambda d, p: strfence.truncate_chars_for_suffix(d, p("max_chars"), p("suffix_chars")),
    "clamp_str_lines": lambda d, p: strfence.preview.clamp_lines(d, p("max_bytes")),
    "clamp_str_lines_for_suffix": lambda d, p: strfence.preview.clamp_lines_for_suffix(d, p("max_bytes"), p("suffix_bytes")),
    "clamp_str_max_lines": lambda d, p: strfence.preview.clamp_max_lines(d, p("max_lines"), p("max_bytes")),
    "clamp_utf8_max_lines_for_suffix": lambda d, p: strfence.preview.clamp_max_lines_for_suffix(
        d, p("max_lines"), p("max_bytes"), p("suffix_bytes")
    ),
    "clamp_str_words": lambda d, p: strfence.preview.clamp_words(d, p("max_bytes")),
    "clamp_str_words_for_suffix": lambda d, p: strfence.preview.clamp_words_for_suffix(d, p("max_bytes"), p("suffix_bytes")),
    "clamp_str_utf16": lambda d, p: strfence.utf16.clamp_utf16(d, p("max_units")),
    "clamp_str_utf16_for_suffix": lambda d, p: strfence.utf16.clamp_utf16_for_suffix(d, p("max_units"), p("suffix_units")),
    "clamp_utf8_json_escaped": lambda d, p: strfence.json.clamp_json(d, p("max_escaped_bytes")),
    "clamp_utf8_json_escaped_for_suffix": lambda d, p: strfence.json.clamp_json_for_suffix(d, p("max_escaped_bytes"), p("suffix_escaped_bytes")),
    "clamp_utf8_xml_escaped": lambda d, p: strfence.xml.clamp_xml(d, p("max_escaped_bytes")),
    "clamp_utf8_xml_escaped_for_suffix": lambda d, p: strfence.xml.clamp_xml_for_suffix(d, p("max_escaped_bytes"), p("suffix_escaped_bytes")),
    "clamp_utf8_csv_field": lambda d, p: strfence.csv.clamp_csv(d, p("max_encoded_bytes")),
    "clamp_utf8_csv_field_for_suffix": lambda d, p: strfence.csv.clamp_csv_for_suffix(d, p("max_encoded_bytes"), p("suffix_bytes")),
    "clamp_utf8_percent_encoded": lambda d, p: strfence.url.clamp_url(d, p("max_encoded_bytes")),
    "clamp_utf8_percent_encoded_for_suffix": lambda d, p: strfence.url.clamp_url_for_suffix(d, p("max_encoded_bytes"), p("suffix_encoded_bytes")),
    "clamp_utf8_until_nul": lambda d, p: strfence.cstr.clamp_until_nul(d, p("max_bytes")),
    "clamp_utf8_until_nul_plan": lambda d, p: strfence.cstr.clamp_until_nul_plan(d, p("max_bytes")),
    "clamp_utf8_until_nul_for_suffix": lambda d, p: strfence.cstr.clamp_until_nul_for_suffix(d, p("max_bytes"), p("suffix_bytes")),
    "clamp_utf8_nul_sanitized": lambda d, p: strfence.cstr.clamp_nul_sanitized(d, p("max_bytes")),
    "clamp_utf8_nul_sanitized_for_suffix": lambda d, p: strfence.cstr.clamp_nul_sanitized_for_suffix(d, p("max_bytes"), p("suffix_bytes")),
    "clamp_str_markdown": lambda d, p: strfence.markdown.clamp_markdown(d, p("max_bytes")),
    "clamp_str_markdown_for_suffix": lambda d, p: strfence.markdown.clamp_markdown_for_suffix(d, p("max_bytes"), p("suffix_bytes")),
    "clamp_utf8_markdown": lambda d, p: strfence.markdown.clamp_markdown(d, p("max_bytes")),
    "clamp_utf8_markdown_for_suffix": lambda d, p: strfence.markdown.clamp_markdown_for_suffix(d, p("max_bytes"), p("suffix_bytes")),
}

# Single-call ops that return a plain value: op -> (callable, field).
VALUE_CALLS = {
    "floor_char_boundary": (lambda d, p: strfence.floor_char_boundary(d, p("index")), "boundary"),
    "chunk_utf8": (lambda d, p: list(strfence.chunk(d, p("max_bytes"), output="bytes")), "chunks"),
    "utf16_len": (lambda d, p: strfence.utf16.utf16_len(d), "utf16_len"),
    "json_escaped_len": (lambda d, p: strfence.json.json_escaped_len(d), "escaped_len"),
    "xml_escaped_len": (lambda d, p: strfence.xml.xml_escaped_len(d), "escaped_len"),
    "csv_field_len": (lambda d, p: strfence.csv.csv_field_len(d), "encoded_len"),
    "percent_encoded_len": (lambda d, p: strfence.url.percent_encoded_len(d), "encoded_len"),
    "needs_csv_quoting": (lambda d, p: strfence.csv.needs_csv_quoting(d), "needs_quoting"),
}

MARKDOWN_CHUNKS = ("chunk_str_markdown", "chunk_utf8_markdown")

# Writers into a caller buffer: op -> callable(dst, data, params).
INTO_CALLS = {
    "write_json_escaped_into": lambda dst, d, p: strfence.json.write_json_into(dst, d),
    "write_xml_escaped_into": lambda dst, d, p: strfence.xml.write_xml_into(dst, d),
    "write_csv_field_into": lambda dst, d, p: strfence.csv.write_csv_into(dst, d),
    "write_percent_encoded_into": lambda dst, d, p: strfence.url.write_url_into(dst, d),
    "write_cstr_prefix": lambda dst, d, p: strfence.cstr.write_cstr_prefix(dst, d),
    "write_cstr_prefix_for_suffix": lambda dst, d, p: strfence.cstr.write_cstr_prefix_for_suffix(dst, d, **p.suffix()),
    "write_nul_sanitized": lambda dst, d, p: strfence.cstr.write_nul_sanitized(dst, d, p.flag("nul_terminate")),
}

# Hygiene scans: op -> (callable, a first_* hit carries a char).
HYGIENE_CALLS = {
    "first_bidi_control": (strfence.hygiene.first_bidi_control, True),
    "contains_bidi_control": (strfence.hygiene.contains_bidi_control, False),
    "first_unsafe_display_control": (strfence.hygiene.first_unsafe_display_control, True),
    "contains_unsafe_display_control": (strfence.hygiene.contains_unsafe_display_control, False),
    "first_line_separator_control": (strfence.hygiene.first_line_separator_control, True),
    "contains_line_separator_control": (strfence.hygiene.contains_line_separator_control, False),
    "first_bare_cr": (strfence.hygiene.first_bare_cr, False),
    "contains_bare_cr": (strfence.hygiene.contains_bare_cr, False),
}

PREDICATE_CALLS = {
    "is_bidi_control": strfence.hygiene.is_bidi_control,
    "is_unsafe_display_control": strfence.hygiene.is_unsafe_display_control,
    "is_line_separator_control": strfence.hygiene.is_line_separator_control,
}

# Scripts over one handle: op -> callable(params) that creates it.
STREAMS = {
    "Utf8StreamValidator": lambda p: strfence.Utf8StreamValidator(),
    "StreamClamper": lambda p: strfence.StreamClamper(p.size("max_bytes"), **p.suffix()),
    "StreamChunker": lambda p: strfence.StreamChunker(p.size("max_bytes")),
}
WRITERS = {
    "BoundedWriter": lambda p: strfence.writer.BoundedWriter(p.size("dst_len"), **p.suffix()),
    "BoundedJsonWriter": lambda p: strfence.json.JsonWriter(p.size("dst_len"), **p.suffix()),
    "BoundedUrlWriter": lambda p: strfence.url.UrlWriter(p.size("dst_len"), **p.suffix()),
    "BoundedXmlWriter": lambda p: strfence.xml.XmlWriter(p.size("dst_len"), **p.suffix()),
    "BoundedCStrWriter": lambda p: strfence.cstr.CStrWriter(
        p.size("dst_len"), nul_sanitized=p.flag("nul_sanitized"), **p.suffix()
    ),
}

# The listed counts a result object only has as ``end`` or as the length of its text.
UNNAMED = {
    "StreamClamper": ("retained_prefix_bytes", "written_bytes"),
    "BoundedCStrWriter": ("retained_prefix_bytes",),
}


def input_types(record):
    """The types to pass the input as: both wherever both are taken and the input is text."""
    if record["op"] in STREAMS:
        return [bytes]
    if record["op"] in PREDICATE_CALLS:
        return [str]
    try:
        record["input"].decode("utf-8")
    except UnicodeDecodeError:
        return [bytes]
    return [bytes, str]


def as_type(raw, kind):
    return raw.decode("utf-8") if kind is str else raw


class TestSharedVectors(unittest.TestCase):
    def test_golden_exists_and_is_lf_only(self):
        self.assertTrue(GOLDEN.is_file(), "missing shared vector file: %s" % GOLDEN)
        raw = GOLDEN.read_bytes()
        self.assertNotIn(b"\r", raw, "the golden file is pinned to LF newlines")
        self.assertTrue(raw.startswith(b"# strfence test vectors, schema v1"))

    def test_every_vector_matches_the_python_binding(self):
        text = GOLDEN.read_text(encoding="utf-8")
        ran = []
        for index, record in enumerate(parse(text)):
            with self.subTest(vector=index, op=record["op"], input=record["input"].hex()):
                self.check_record(record)
            ran.append(record["status"])
        # Counted without the parser, which a consumer could call on part of the file.
        held = [line for line in text.splitlines() if line and not line.startswith("#")]
        self.assertEqual(len(ran), len(held), "records run against records held")
        self.assertEqual(set(ran), {"OK", *STATUS.values()})

    # -- the consumer itself ---------------------------------------------------

    CLAMP = "truncate_utf8\t6162\tmax_bytes=1\t-\ttext=61;original_len=2;dropped_bytes=1;was_truncated=true\tOK\t-"
    REFUSED = "truncate_utf8\tff\tmax_bytes=1\t-\t-\tINVALID_UTF8\t0,1,false"
    SCRIPT = "Utf8StreamValidator\t61\t-\tpush:61,finish\t[ok]>[ok];total_bytes=1\tOK\t-"

    CHUNKS = (
        "chunk_utf8_markdown\t6162\tmax_bytes=1\t-\t"
        "chunks=61|62;bodies=61|62;reopens=false|false;closes=false|false\tOK\t-"
    )

    def check_line(self, line):
        (record,) = parse("# records: 1\n%s\n" % line)
        self.check_record(record)

    def test_a_record_this_consumer_cannot_check_fails(self):
        for intact in (self.CLAMP, self.REFUSED, self.SCRIPT, self.CHUNKS):
            self.check_line(intact)
        for intact, old, new, complaint in [
            (self.CLAMP, "truncate_utf8", "truncate", "no Python mapping for op truncate"),
            (self.CLAMP, "=1\t", "=1,padding=1\t", "unknown parameters"),
            (self.CLAMP, "\t-\t", "\tpush:61\t", "a single call takes no steps"),
            (self.CLAMP, "text=", "padding=1;text=", "padding"),
            (self.CLAMP, "\tOK", ";text=62\tOK", "listed twice"),
            (self.CLAMP, "original_len=2;", "", "original_len"),
            (self.CLAMP, "OK\t-", "OK\t0,1,false", "0,1,false"),
            (self.REFUSED, "-\tI", "text=-\tI", "text"),
            (self.REFUSED, "false", "true", "0,1,true"),
            (self.SCRIPT, "\t61", "\t62", "the input of a script is what it pushes"),
            (self.SCRIPT, "61\t-", "61\tpadding=1", "unknown parameters"),
            (self.SCRIPT, "=1\t", "=1;padding=1\t", "padding"),
            (self.SCRIPT, "[ok]>", "[err]>", "'err'"),
            (self.SCRIPT, "OK\t-", "STREAM_FINISHED\t-", "STREAM_FINISHED"),
            (self.CHUNKS, "closes=false", "closes=true", "closes"),
        ]:
            doctored = intact.replace(old, new)
            self.assertNotEqual(doctored, intact)
            with self.subTest(doctored), self.assertRaisesRegex(AssertionError, complaint):
                self.check_line(doctored)

    def test_a_file_missing_a_record_fails(self):
        kept, _, _ = GOLDEN.read_text(encoding="utf-8").rstrip("\n").rpartition("\n")
        with self.assertRaisesRegex(AssertionError, "states .* but holds"):
            parse(kept)

    def test_a_bug_in_one_input_type_is_seen(self):
        truncate = RESULT_CALLS["truncate_utf8"]
        for broken in (bytes, str):

            def off_by_one(data, size):
                return truncate(data, lambda key: size(key) + isinstance(data, broken))

            with self.subTest(broken.__name__), mock.patch.dict(RESULT_CALLS, truncate_utf8=off_by_one):
                with self.assertRaisesRegex(AssertionError, "as %s" % broken.__name__):
                    self.check_line(self.CLAMP)

    def test_ops_run_as_one_input_type_refuse_the_other(self):
        for create in (strfence.Utf8StreamValidator, lambda: strfence.StreamClamper(4), lambda: strfence.StreamChunker(4)):
            handle = create()
            with self.subTest(type(handle).__name__), self.assertRaises(TypeError):
                handle.push("a")
        for op, call in PREDICATE_CALLS.items():
            with self.subTest(op), self.assertRaises(TypeError):
                call(b"a")

    # -- helpers ---------------------------------------------------------------

    def check_record(self, record):
        """Runs a record once per input type and compares everything it holds."""
        for kind in input_types(record):
            params = Params(record["params"])
            fields, outcome = self.run_op(record, params, kind)
            identity = "%s input=%s as %s params=%s steps=%s" % (
                record["op"],
                record["input"].hex(),
                kind.__name__,
                record["params"],
                record["steps"],
            )
            self.assertEqual(outcome, (record["status"], record["detail"]), identity)
            self.assertEqual(fields, record["fields"], identity)
            # True == 1 and False == 0, so the types are compared apart.
            types = [{key: type(value) for key, value in side.items()} for side in (fields, record["fields"])]
            self.assertEqual(types[0], types[1], identity)
            self.assertEqual(params.unread, set(), "unknown parameters: %s" % identity)

    def run_op(self, record, params, kind):
        """Returns the fields a run produced, and its status and detail."""
        op = record["op"]
        try:
            if op in STREAMS or op in WRITERS:
                return self.run_script(record, params, kind)
            return self.run_call(record, params, kind), ("OK", "-")
        except strfence.StrfenceError as exc:
            self.assertEqual(getattr(exc, "chunks", []), [], "only a chunker step emits before it fails")
            return {}, failure(exc)

    def run_call(self, record, params, kind):
        """The fields of a single-call op; a refused input raises."""
        op = record["op"]
        self.assertEqual(record["steps"], [], "a single call takes no steps")
        data = as_type(record["input"], kind)
        if op in RESULT_CALLS:
            return self.fields_of(record, RESULT_CALLS[op](data, params.size))
        if op in VALUE_CALLS:
            call, field = VALUE_CALLS[op]
            return {field: call(data, params.size)}
        if op in MARKDOWN_CHUNKS:
            return self.markdown_chunks(record, strfence.markdown.chunk_markdown(data, params.size("max_bytes")))
        if op in INTO_CALLS:
            dst = bytearray([FILL]) * params.size("dst_len")
            result = INTO_CALLS[op](dst, data, params)
            written = result.written_bytes
            if hasattr(result, "nul_terminated"):
                tail = bytes(dst[written:])
                self.assertEqual(tail, (b"\x00" if result.nul_terminated else b"").ljust(len(tail), bytes([FILL])))
            return self.fields_of(record, result, text=bytes(dst[:written]))
        if op in HYGIENE_CALLS:
            call, carries_char = HYGIENE_CALLS[op]
            hit = call(data)
            if op.startswith("contains_"):
                return {"found": hit}
            if hit is None:
                return {"found": False}
            if not carries_char:
                return {"found": True, "offset": hit}
            offset, scalar = hit
            return {"found": True, "offset": offset, "char": scalar.encode("utf-8")}
        if op in PREDICATE_CALLS:
            return {"result": PREDICATE_CALLS[op](data)}
        self.fail("no Python mapping for op %s" % op)

    def markdown_chunks(self, record, chunks):
        """The four lists of the chunks, whose remaining attributes follow from them."""
        fields, start = {"chunks": [], "bodies": [], "reopens": [], "closes": []}, 0
        for chunk in chunks:
            text, body = chunk.text.encode("utf-8"), chunk.body.encode("utf-8")
            fields["chunks"].append(text)
            fields["bodies"].append(body)
            fields["reopens"].append(chunk.reopens_fence)
            fields["closes"].append(chunk.closes_fence)
            self.assertEqual(
                attributes(chunk),
                {
                    "text": chunk.text,
                    "body": chunk.body,
                    "start": start,
                    "end": start + len(body),
                    "rendered_len": len(text),
                    "reopens_fence": chunk.reopens_fence,
                    "closes_fence": chunk.closes_fence,
                },
            )
            self.assertEqual(bytes(chunk.slice(record["input"])), body)
            start += len(body)
        return fields

    def run_script(self, record, params, kind):
        """Calls one method per step; every error after the first has to repeat it."""
        op = record["op"]
        pushed = b"".join(unhex(step.partition(":")[2]) for step in record["steps"] if ":" in step)
        self.assertEqual(pushed, record["input"], "the input of a script is what it pushes")
        handle = {**STREAMS, **WRITERS}[op](params)
        fields, outcome = {"steps": []}, ("OK", "-")
        for step in record["steps"]:
            name, _, payload = step.partition(":")
            self.assertIn(name, ("push", "write", "flush", "recover", "finish"))
            arguments = [as_type(unhex(payload), kind)] if name in ("push", "write") else []
            try:
                returned = getattr(handle, name)(*arguments)
            except strfence.StrfenceError as exc:
                if outcome[0] == "OK":
                    outcome = failure(exc)
                self.assertEqual(failure(exc), outcome, "a later error repeats the first")
                items = [chunk.encode("utf-8") for chunk in getattr(exc, "chunks", [])] + ["err"]
            else:
                items = ["ok"]
                if op == "StreamChunker":
                    if name == "recover":
                        returned = [] if returned is None else [returned]
                    items = [chunk.encode("utf-8") for chunk in returned]
                elif name == "finish" and op == "Utf8StreamValidator":
                    self.assertEqual(returned, handle.total_bytes)
                elif name == "finish":
                    fields.update(self.fields_of(record, returned))
            fields["steps"].append(items)
            if name == "push" and op != "StreamChunker":
                fields["total_bytes"] = handle.total_bytes
        return fields, outcome

    def fields_of(self, record, result, **extra):
        """The attributes of a result object under the names the record lists.

        What the record does not list has to follow from the rest, which makes an
        unlisted ``suffix_applied`` false. An attribute without such a rule stays
        in and fails the comparison.
        """
        observed = dict(attributes(result), **extra)
        for name in ("text", "body"):
            if isinstance(observed.get(name), str):
                observed[name] = observed[name].encode("utf-8")
        retained = observed["original_len"] - observed["dropped_bytes"]
        follows = {
            "end": retained,
            "retained_prefix_bytes": retained,
            "retained_raw_bytes": retained,
            "written_bytes": len(observed["text"]),
            "bytes": observed["text"],
            "bytes_with_nul": observed["text"] + b"\x00" if observed.get("nul_terminated") else b"",
            "needs_quoting": observed.get("quoted"),
            "suffix_applied": False,
        }
        listed = record["fields"]
        for name in follows:
            if name in observed and name not in listed:
                self.assertEqual(observed.pop(name), follows[name], "%s of %s" % (name, record["op"]))
            elif name in listed and name in UNNAMED.get(record["op"], ()):
                observed[name] = follows[name]
        return observed


if __name__ == "__main__":
    unittest.main()
