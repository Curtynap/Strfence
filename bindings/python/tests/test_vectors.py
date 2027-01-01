"""Shared cross-language test vectors (``tests/support/strfence-vectors.tsv``).

Every record of the golden file is driven through the installed ``strfence``
package and compared against the parsed golden only, never against freshly
computed core output, so the binding is checked against the same known outputs
as the Rust core (``tests/vectors.rs``) and the C ABI
(``bindings/c/tests/vectors_ffi.rs``). The file is located relative to this
module, never the working directory: ``dev/verify_wheel.py`` runs the suite
from a temporary root with ``-I``. The schema is the file's leading ``#`` block.
"""

import unittest
from pathlib import Path

import strfence
import strfence.csv
import strfence.cstr
import strfence.hygiene
import strfence.json
import strfence.preview
import strfence.url
import strfence.utf16
import strfence.writer
import strfence.xml


GOLDEN = Path(__file__).resolve().parents[3] / "tests" / "support" / "strfence-vectors.tsv"

# The status vocabulary -> the exception the binding raises (None for OK).
STATUS_EXCEPTION = {
    "OK": None,
    "INVALID_UTF8": strfence.StrfenceUtf8Error,
    "ZERO_LIMIT": strfence.ZeroLimitError,
    "CHARACTER_TOO_WIDE": strfence.CharacterTooWideError,
    "BUFFER_TOO_SMALL": strfence.BufferTooSmallError,
    "STREAM_FINISHED": strfence.StreamFinishedError,
}

# The byte every destination is prefilled with, so a zero can only be a terminator.
FILL = 0xAA

# Every strfence exception, for the script steps that may fail mid-script.
STRFENCE_ERRORS = (strfence.StrfenceError,)

# The ops whose Rust form takes &str: the golden guarantees valid UTF-8 for them.
STR_OPS = frozenset(
    [
        "truncate_str",
        "clamp_str_for_suffix",
        "clamp_str_chars",
        "clamp_str_chars_for_suffix",
        "floor_char_boundary",
        "clamp_str_lines",
        "clamp_str_lines_for_suffix",
        "clamp_str_max_lines",
        "clamp_str_words",
        "clamp_str_words_for_suffix",
        "utf16_len",
        "clamp_str_utf16",
        "clamp_str_utf16_for_suffix",
        "write_json_escaped_into",
        "write_xml_escaped_into",
        "write_csv_field_into",
        "write_percent_encoded_into",
        "write_cstr_prefix",
        "write_cstr_prefix_for_suffix",
        "write_nul_sanitized",
    ]
)


def unhex(text):
    return b"" if text == "-" else bytes.fromhex(text)


def hexlify(data):
    return data.hex()


def parse_pairs(text):
    """Parses ``-`` or comma-separated ``key=value`` pairs into an ordered dict."""
    if text in ("", "-"):
        return {}
    pairs = {}
    for item in text.split(","):
        key, _, value = item.partition("=")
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
    """Parses the golden file into one dict per record."""
    records = []
    for line in text.splitlines():
        if not line or line.startswith("#"):
            continue
        op, input_hex, params, steps, expected, status, detail = line.split("\t")
        step_results = None
        if expected != "-" and expected.startswith("["):
            step_results, _, expected = expected.partition(";")
            step_results = parse_step_results(step_results)
        fields = {}
        for item in expected.split(";") if expected not in ("", "-") else []:
            key, _, value = item.partition("=")
            if key in ("text", "char"):
                fields[key] = unhex(value)
            elif key == "chunks":
                fields[key] = [] if value == "-" else [unhex(chunk) for chunk in value.split("|")]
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
                "step_results": step_results,
                "fields": fields,
                "status": status,
                "detail": detail,
            }
        )
    return records


def size(record, key, data):
    """A numeric parameter; ``max`` stands for every value at or above the input length."""
    value = record["params"][key]
    return len(data) + 1024 if value == "max" else int(value)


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


def detail_numbers(record):
    return [int(part) for part in record["detail"].split(",") if part not in ("true", "false")]


def boolean_param(record, key):
    return record["params"][key] == "true"


def suffix_text(record):
    suffix = record["params"].get("suffix_hex")
    return "" if suffix is None else unhex(suffix).decode("utf-8")


# Single-call ops that return a result object: op -> callable(data, size).
# ``size`` resolves a numeric parameter, mapping ``max`` to a value at or above the input length.
RESULT_CALLS = {
    "truncate_utf8": lambda d, p: strfence.truncate(d, p("max_bytes")),
    "clamp_utf8_for_suffix": lambda d, p: strfence.truncate_for_suffix(d, p("max_bytes"), p("suffix_bytes")),
    "truncate_str": lambda d, p: strfence.truncate(d, p("max_bytes")),
    "clamp_str_for_suffix": lambda d, p: strfence.truncate_for_suffix(d, p("max_bytes"), p("suffix_bytes")),
    "clamp_str_chars": lambda d, p: strfence.truncate_chars(d, p("max_chars")),
    "clamp_str_chars_for_suffix": lambda d, p: strfence.truncate_chars_for_suffix(d, p("max_chars"), p("suffix_chars")),
    "clamp_str_lines": lambda d, p: strfence.preview.clamp_lines(d, p("max_bytes")),
    "clamp_str_lines_for_suffix": lambda d, p: strfence.preview.clamp_lines_for_suffix(d, p("max_bytes"), p("suffix_bytes")),
    "clamp_str_max_lines": lambda d, p: strfence.preview.clamp_max_lines(d, p("max_lines"), p("max_bytes")),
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

# Writers into a caller buffer: op -> callable(dst, data, record).
INTO_CALLS = {
    "write_json_escaped_into": lambda dst, d, r: strfence.json.write_json_into(dst, d),
    "write_xml_escaped_into": lambda dst, d, r: strfence.xml.write_xml_into(dst, d),
    "write_csv_field_into": lambda dst, d, r: strfence.csv.write_csv_into(dst, d),
    "write_percent_encoded_into": lambda dst, d, r: strfence.url.write_url_into(dst, d),
    "write_cstr_prefix": lambda dst, d, r: strfence.cstr.write_cstr_prefix(dst, d),
    "write_cstr_prefix_for_suffix": lambda dst, d, r: strfence.cstr.write_cstr_prefix_for_suffix(dst, d, suffix_text(r)),
    "write_nul_sanitized": lambda dst, d, r: strfence.cstr.write_nul_sanitized(dst, d, boolean_param(r, "nul_terminate")),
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


class TestSharedVectors(unittest.TestCase):
    def test_golden_exists_and_is_lf_only(self):
        self.assertTrue(GOLDEN.is_file(), "missing shared vector file: %s" % GOLDEN)
        raw = GOLDEN.read_bytes()
        self.assertNotIn(b"\r", raw, "the golden file is pinned to LF newlines")
        self.assertTrue(raw.startswith(b"# strfence test vectors, schema v1"))

    def test_every_vector_matches_the_python_binding(self):
        records = parse(GOLDEN.read_text(encoding="utf-8"))
        self.assertGreater(len(records), 150)
        statuses = set()
        for index, record in enumerate(records):
            status = self.run_record(record, index)
            statuses.add(status)
        self.assertEqual(
            statuses,
            {"OK", "INVALID_UTF8", "ZERO_LIMIT", "CHARACTER_TOO_WIDE", "BUFFER_TOO_SMALL", "STREAM_FINISHED"},
        )

    # -- helpers ---------------------------------------------------------------

    def identity(self, record):
        return "%s input=%s params=%s steps=%s" % (
            record["op"],
            hexlify(record["input"]),
            record["params"],
            record["steps"],
        )

    def data_for(self, record):
        data = record["input"]
        return data.decode("utf-8") if record["op"] in STR_OPS else data

    def check_exception(self, record, exc, chunks=None):
        """Checks a raised exception against the record's status and detail.

        ``chunks`` are the ``str`` pieces a chunker step emitted before failing;
        every other call raises with an empty ``chunks`` list.
        """
        status = record["status"]
        self.assertIsInstance(exc, STATUS_EXCEPTION[status], self.identity(record))
        if status == "INVALID_UTF8":
            valid_up_to, error_len, incomplete = record["detail"].split(",")
            self.assertEqual(exc.valid_up_to, int(valid_up_to), self.identity(record))
            self.assertEqual(exc.error_len, None if incomplete == "true" else int(error_len), self.identity(record))
            self.assertEqual(exc.chunks, [] if chunks is None else chunks, self.identity(record))
        elif status == "CHARACTER_TOO_WIDE":
            offset, required, limit = (int(part) for part in record["detail"].split(","))
            self.assertEqual((exc.offset, exc.required, exc.limit), (offset, required, limit), self.identity(record))
        elif status == "BUFFER_TOO_SMALL":
            self.assertEqual(exc.provided, detail_numbers(record)[0], self.identity(record))

    def check_fields(self, record, observed):
        """Compares every expected final field with what the binding produced."""
        for key, expected in record["fields"].items():
            if key not in observed and key == "retained_prefix_bytes":
                # The C-FFI writer names the retained count retained_raw_bytes.
                observed = dict(observed, retained_prefix_bytes=observed.get("retained_raw_bytes", observed.get("end")))
            self.assertIn(key, observed, "%s: nothing observed for %s" % (self.identity(record), key))
            actual = observed[key]
            if key == "text" and isinstance(actual, str):
                actual = actual.encode("utf-8")
            self.assertEqual(actual, expected, "%s: %s" % (self.identity(record), key))
        if "retained_prefix_bytes" in record["fields"]:
            # `end` and the retained count exclude an applied suffix alike.
            expected = record["fields"]["retained_prefix_bytes"]
            for name in ("end", "retained_prefix_bytes", "retained_raw_bytes"):
                if name in observed:
                    self.assertEqual(observed[name], expected, "%s: %s" % (self.identity(record), name))

    def check_terminator(self, record, dst, written, nul_terminated):
        if nul_terminated:
            self.assertEqual(dst[written], 0, self.identity(record))
        self.assertTrue(all(byte == FILL for byte in dst[written + int(nul_terminated) :]), self.identity(record))

    def step_results(self, record, index):
        results = record["step_results"]
        self.assertIsNotNone(results, self.identity(record))
        self.assertLess(index, len(results), self.identity(record))
        return results[index]

    def check_step_ok(self, record, index, emitted=None):
        items = self.step_results(record, index)
        self.assertNotIn("err", items, "%s: step %d" % (self.identity(record), index))
        if emitted is None:
            self.assertEqual(items, ["ok"], "%s: step %d" % (self.identity(record), index))
        else:
            self.assertEqual(items, emitted, "%s: step %d" % (self.identity(record), index))

    def check_step_error(self, record, index, exc, chunker=False):
        items = self.step_results(record, index)
        self.assertEqual(items[-1] if items else None, "err", "%s: step %d" % (self.identity(record), index))
        if chunker and isinstance(exc, strfence.StrfenceUtf8Error):
            # A chunker step that emitted chunks before failing lists them before `err`.
            self.assertEqual(items[:-1], [chunk.encode("utf-8") for chunk in exc.chunks], "%s: step %d" % (self.identity(record), index))
            self.check_exception(record, exc, chunks=exc.chunks)
        else:
            self.check_exception(record, exc)

    # -- dispatch --------------------------------------------------------------

    def run_record(self, record, index):
        op = record["op"]
        with self.subTest(vector=index, op=op, input=hexlify(record["input"])):
            if op == "Utf8StreamValidator":
                self.run_validator(record)
            elif op == "StreamClamper":
                self.run_clamper(record)
            elif op == "StreamChunker":
                self.run_chunker(record)
            elif op in ("BoundedWriter", "BoundedJsonWriter", "BoundedUrlWriter", "BoundedXmlWriter", "BoundedCStrWriter"):
                self.run_writer(record)
            elif op in RESULT_CALLS:
                self.run_result_call(record)
            elif op in VALUE_CALLS:
                self.run_value_call(record)
            elif op in INTO_CALLS:
                self.run_into_call(record)
            elif op in HYGIENE_CALLS:
                self.run_hygiene_scan(record)
            elif op in PREDICATE_CALLS:
                self.run_predicate(record)
            else:
                self.fail("no Python mapping for op %s" % op)
        return record["status"]

    def expect(self, record, call):
        """Runs ``call``; on a failing record checks the exception instead."""
        if record["status"] == "OK":
            return call()
        with self.assertRaises(STATUS_EXCEPTION[record["status"]]) as caught:
            call()
        self.check_exception(record, caught.exception)
        return None

    def run_result_call(self, record):
        data = self.data_for(record)
        params = record["params"]

        def p(key):
            return size(record, key, data)

        result = self.expect(record, lambda: RESULT_CALLS[record["op"]](data, p))
        if result is not None:
            self.check_fields(record, attributes(result))

    def run_value_call(self, record):
        data = self.data_for(record)
        call, field = VALUE_CALLS[record["op"]]
        params = record["params"]

        def p(key):
            return size(record, key, data)

        value = self.expect(record, lambda: call(data, p))
        if value is not None:
            self.check_fields(record, {field: value})

    def run_into_call(self, record):
        data = self.data_for(record)
        dst = bytearray([FILL]) * int(record["params"]["dst_len"])
        result = self.expect(record, lambda: INTO_CALLS[record["op"]](dst, data, record))
        if result is None:
            return
        observed = attributes(result)
        observed["text"] = bytes(dst[: result.written_bytes])
        if "nul_terminated" in observed:
            self.check_terminator(record, dst, result.written_bytes, result.nul_terminated)
        self.check_fields(record, observed)

    def run_hygiene_scan(self, record):
        call, carries_char = HYGIENE_CALLS[record["op"]]
        hit = self.expect(record, lambda: call(self.data_for(record)))
        if record["status"] != "OK":
            return
        if record["op"].startswith("contains_"):
            # A contains_* scan answers with a bool: False is a clean scan, not a missing offset.
            self.assertIsInstance(hit, bool, self.identity(record))
            observed = {"found": hit}
        elif hit is None:
            observed = {"found": False}
        elif carries_char:
            offset, scalar = hit
            observed = {"found": True, "offset": offset, "char": scalar.encode("utf-8")}
        else:
            observed = {"found": True, "offset": hit}
        self.check_fields(record, observed)

    def run_predicate(self, record):
        data = record["input"]
        self.assertEqual(len(data.decode("utf-8")), 1, self.identity(record))
        value = self.expect(record, lambda: PREDICATE_CALLS[record["op"]](data.decode("utf-8")))
        if value is not None:
            self.check_fields(record, {"result": value})

    # -- scripts ---------------------------------------------------------------

    def run_validator(self, record):
        validator = strfence.Utf8StreamValidator()
        pushes = [i for i, step in enumerate(record["steps"]) if step.startswith("push:")]
        for index, step in enumerate(record["steps"]):
            kind, _, payload = step.partition(":")
            try:
                if kind == "push":
                    validator.push(unhex(payload))
                elif kind == "finish":
                    validator.finish()
                else:
                    self.fail("%s: %s is not a validator step" % (self.identity(record), step))
            except STRFENCE_ERRORS as exc:
                self.check_step_error(record, index, exc)
            else:
                self.check_step_ok(record, index)
            if pushes and index == pushes[-1]:
                self.assertEqual(
                    record["fields"].get("total_bytes"),
                    validator.total_bytes,
                    "%s: total_bytes after step %d" % (self.identity(record), index),
                )

    def run_clamper(self, record):
        clamper = strfence.StreamClamper(size(record, "max_bytes", record["input"]))
        pushes = [i for i, step in enumerate(record["steps"]) if step.startswith("push:")]
        for index, step in enumerate(record["steps"]):
            kind, _, payload = step.partition(":")
            try:
                if kind == "push":
                    clamper.push(unhex(payload))
                elif kind == "finish":
                    result = clamper.finish()
                else:
                    self.fail("%s: %s is not a clamper step" % (self.identity(record), step))
            except STRFENCE_ERRORS as exc:
                self.check_step_error(record, index, exc)
            else:
                self.check_step_ok(record, index)
            if pushes and index == pushes[-1]:
                self.assertEqual(
                    record["fields"].get("total_bytes"),
                    clamper.total_bytes,
                    "%s: total_bytes after step %d" % (self.identity(record), index),
                )
        if record["status"] == "OK" and record["steps"][-1] == "finish":
            observed = attributes(result)
            observed["total_bytes"] = record["fields"].get("total_bytes")
            self.check_fields(record, observed)

    def run_chunker(self, record):
        max_bytes = size(record, "max_bytes", record["input"])
        try:
            chunker = strfence.StreamChunker(max_bytes)
        except strfence.BufferTooSmallError as exc:
            self.assertEqual(record["steps"], [], self.identity(record))
            self.check_exception(record, exc)
            return
        for index, step in enumerate(record["steps"]):
            kind, _, payload = step.partition(":")
            try:
                if kind == "push":
                    emitted = chunker.push(unhex(payload))
                elif kind == "flush":
                    emitted = chunker.flush()
                elif kind == "finish":
                    emitted = chunker.finish()
                elif kind == "recover":
                    recovered = chunker.recover()
                    emitted = [] if recovered is None else [recovered]
                else:
                    self.fail("%s: %s is not a chunker step" % (self.identity(record), step))
            except STRFENCE_ERRORS as exc:
                self.check_step_error(record, index, exc, chunker=True)
            else:
                self.check_step_ok(record, index, [chunk.encode("utf-8") for chunk in emitted])

    def run_writer(self, record):
        op = record["op"]
        capacity = int(record["params"]["dst_len"])
        suffix = suffix_text(record)
        if op == "BoundedWriter":
            writer = strfence.writer.BoundedWriter(capacity, suffix=suffix)
        elif op == "BoundedJsonWriter":
            writer = strfence.json.JsonWriter(capacity)
        elif op == "BoundedUrlWriter":
            writer = strfence.url.UrlWriter(capacity)
        elif op == "BoundedXmlWriter":
            writer = strfence.xml.XmlWriter(capacity)
        else:
            writer = strfence.cstr.CStrWriter(capacity, nul_sanitized=boolean_param(record, "nul_sanitized"), suffix=suffix)
        for index, step in enumerate(record["steps"]):
            kind, _, payload = step.partition(":")
            if kind == "write":
                writer.write(unhex(payload).decode("utf-8"))
                self.check_step_ok(record, index)
            elif kind == "finish":
                result = writer.finish()
                self.check_step_ok(record, index)
            else:
                self.fail("%s: %s is not a writer step" % (self.identity(record), step))
        observed = attributes(result)
        if "nul_terminated" in observed:
            self.assertEqual(result.bytes_with_nul[-1:], b"\x00" if result.nul_terminated else b"", self.identity(record))
        self.check_fields(record, observed)


if __name__ == "__main__":
    unittest.main()
