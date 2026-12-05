"""Keep per-capture JSON decoding consistent with the original strict reader."""
import unittest

from clippy_json import decode_record, make_record_decoder


class CaptureDecoderTests(unittest.TestCase):
    def test_encoder_detection_and_recovery_after_conflicting_keys(self):
        decode = make_record_decoder()
        for codec in ("utf-8", "utf-8-sig", "utf-16", "utf-32"):
            with self.subTest(codec=codec):
                # The two spellings decode to the same JSON field name.
                duplicate = r'{"span":{"key":1,"k\u0065y":2}}'.encode(codec)
                for reader in (decode, decode_record):
                    with self.assertRaises(ValueError):
                        reader(duplicate)
                    self.assertEqual(reader('{"node":"é"}'.encode(codec)), {"node": "é"})

    def test_parser_reuse_preserves_the_nesting_boundary(self):
        decode = make_record_decoder()

        def accepted(reader, depth):
            record = b'{"metadata":' + b'[' * depth + b'0' + b']' * depth + b'}'
            try:
                reader(record)
            except RecursionError:
                return False
            return True

        # Find this interpreter's limit from the same caller depth as the
        # prepared decoder. CPython versions use different scanner limits.
        low, high = 0, 128
        while high < 8192 and accepted(decode_record, high):
            low, high = high, 2 * high
        while high - low > 1:
            middle = (low + high) // 2
            if accepted(decode_record, middle):
                low = middle
            else:
                high = middle
        for depth in range(low - 1, high + 2):
            with self.subTest(depth=depth):
                self.assertEqual(accepted(decode, depth), accepted(decode_record, depth))

    def test_utf8_fast_path_preserves_whitespace_extra_data_and_duplicate_checks(self):
        decode = make_record_decoder()
        for valid, expected in (
            (b'{"a":1}\n', {"a": 1}),
            (b'{"a":1}\r\n', {"a": 1}),
            (b'{"a":1}   \t\n', {"a": 1}),
            (bytearray(b'{"a":1}\n'), {"a": 1}),
            ('{"a":1}\n', {"a": 1}),
        ):
            with self.subTest(valid=valid):
                self.assertEqual(decode(valid), expected)
                self.assertEqual(decode_record(valid), expected)

        for invalid in (
            b'{"a":1}{"b":2}\n',
            b'{"a":1}\x0c',
            b'{"a":1,"a":2}\n',
            b'{"a":1,"\\u0061":2}\n',
            b'{"nested":{"x":1,"x":2}}\n',
            b'{"bad":}\n',
            b'{"a":"\xff"}\n',
        ):
            with self.subTest(invalid=invalid):
                with self.assertRaises(ValueError):
                    decode(invalid)
                with self.assertRaises(ValueError):
                    decode_record(invalid)
