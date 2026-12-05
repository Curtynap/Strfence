"""Decode native Clippy records used to verify local suggestions."""
import json
import re

_JSON_WHITESPACE = re.compile(r"[ \t\n\r]*").match


def _unique_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("duplicate field in native Clippy record")
    return fields


def _decode_line(line, raw_decode, prepared_decoder):
    if type(line) is bytes and line.startswith(b'{"'):
        text = line.decode("utf-8", "surrogatepass")
        obj, end = raw_decode(text, 0)
        length = len(text)
        if end == length or (end + 1 == length and text[end] == "\n"):
            return obj
        end = _JSON_WHITESPACE(text, end).end()
        if end != length:
            raise json.JSONDecodeError("Extra data", text, end)
        return obj
    return json.loads(line, cls=prepared_decoder)


def decode_record(line):
    """Require a single value for every field, including nested edit spans."""
    decoder = json.JSONDecoder(object_pairs_hook=_unique_fields)

    def prepared_decoder():
        return decoder

    return _decode_line(line, decoder.raw_decode, prepared_decoder)


def make_record_decoder():
    """Reuse one strict decoder for the records of a single nonempty capture."""
    decoder = json.JSONDecoder(object_pairs_hook=_unique_fields)
    raw_decode = decoder.raw_decode

    def prepared_decoder():
        return decoder

    def decode(line):
        return _decode_line(line, raw_decode, prepared_decoder)

    return decode
