"""Verify a Strfence sealed archive against its independently recorded ledger SHA-256."""

import hashlib
import io
import json
import re
import struct
import sys
import zlib

_BLOCKSIZE = 512
_ZERO_BLOCK = bytes(_BLOCKSIZE)
_SHA256_FULLMATCH = re.compile("[0-9a-f]{64}").fullmatch
_GZIP_WBITS = 16 + zlib.MAX_WBITS
_READ_CHUNK = 128 * 1024
_FEED_CHUNK = 16 * 1024
_DECOMPRESS_CHUNK = 128 * 1024


class _GzipStream:
    """Forward-optimized RFC 1952 gzip reader backed directly by C zlib."""

    def __init__(self, path):
        self._raw = open(path, "rb", buffering=0)
        self._decomp = None
        self._seen_member = False
        self._in_buf = b""
        self._in_view = memoryview(b"")
        self._in_pos = 0
        self._in_len = 0
        self._in_eof = False
        self._out = b""
        self._out_view = memoryview(b"")
        self._out_pos = 0
        self._out_len = 0
        self._offset = 0

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()

    def close(self):
        self._out_view.release()
        self._out_view = memoryview(b"")
        self._out = b""
        self._out_pos = 0
        self._out_len = 0
        self._in_view.release()
        self._in_view = memoryview(b"")
        self._in_buf = b""
        self._in_pos = 0
        self._in_len = 0
        self._decomp = None
        raw, self._raw = self._raw, None
        if raw is not None:
            raw.close()

    def readable(self):
        return True

    def seekable(self):
        return True

    def tell(self):
        return self._offset

    def _set_in_buf(self, data):
        self._in_view.release()
        self._in_buf = data
        self._in_view = memoryview(data)
        self._in_pos = 0
        self._in_len = len(data)

    def _read_in(self):
        if self._in_eof:
            return False
        chunk = self._raw.read(_READ_CHUNK)
        if not chunk:
            self._in_eof = True
            return False
        self._set_in_buf(chunk)
        return True

    def _fill(self):
        self._out_view.release()
        self._out_view = memoryview(b"")
        self._out = b""
        self._out_pos = 0
        self._out_len = 0
        while True:
            decomp = self._decomp
            if decomp is None:
                while True:
                    if self._in_pos >= self._in_len:
                        if not self._read_in():
                            return False
                    if self._seen_member:
                        # Skip inter-member / trailing NUL bytes per RFC 1952 / gzip.py.
                        pos = self._in_pos
                        if self._in_buf[pos] == 0:
                            rest = self._in_buf[pos:].lstrip(b"\0")
                            if not rest:
                                self._in_pos = self._in_len
                                continue
                            self._in_pos = self._in_len - len(rest)
                    break
                decomp = self._decomp = zlib.decompressobj(_GZIP_WBITS)
                self._seen_member = True

            tail = decomp.unconsumed_tail
            if tail:
                out = decomp.decompress(tail, _DECOMPRESS_CHUNK)
            else:
                if self._in_pos >= self._in_len:
                    if not self._read_in():
                        raise EOFError("Compressed file ended before the end-of-stream marker was reached")
                start = self._in_pos
                end = start + _FEED_CHUNK
                if end > self._in_len:
                    end = self._in_len
                self._in_pos = end
                out = decomp.decompress(self._in_view[start:end], _DECOMPRESS_CHUNK)

            if decomp.eof:
                flushed = decomp.flush()
                if flushed:
                    out = out + flushed if out else flushed
                unused = decomp.unused_data
                if unused:
                    if self._in_pos < self._in_len:
                        self._set_in_buf(unused + self._in_buf[self._in_pos:])
                    else:
                        self._set_in_buf(unused)
                self._decomp = None

            if out:
                self._out = out
                self._out_view = memoryview(out)
                self._out_pos = 0
                self._out_len = len(out)
                return True

    def read(self, size=-1):
        if size == 0:
            return b""
        if size is not None and size > 0:
            pos = self._out_pos
            end = pos + size
            if end <= self._out_len:
                self._out_pos = end
                self._offset += size
                return self._out[pos:end]
            chunks = []
            remaining = size
            if pos < self._out_len:
                chunks.append(self._out[pos:])
                take = self._out_len - pos
                self._out_pos = self._out_len
                self._offset += take
                remaining -= take
            while remaining and self._fill():
                take = remaining if remaining < self._out_len else self._out_len
                chunks.append(self._out[:take] if take < self._out_len else self._out)
                self._out_pos = take
                self._offset += take
                remaining -= take
            return b"".join(chunks)
        chunks = []
        if self._out_pos < self._out_len:
            chunks.append(self._out[self._out_pos:])
            self._offset += self._out_len - self._out_pos
            self._out_pos = self._out_len
        while self._fill():
            chunks.append(self._out)
            self._offset += self._out_len
            self._out_pos = self._out_len
        return b"".join(chunks)

    def read_exact(self, size):
        data = self.read(size)
        if len(data) != size:
            import tarfile
            raise tarfile.ReadError("unexpected end of data")
        return data

    def _rewind(self):
        self._raw.seek(0)
        self._decomp = None
        self._seen_member = False
        self._set_in_buf(b"")
        self._in_eof = False
        self._out_view.release()
        self._out_view = memoryview(b"")
        self._out = b""
        self._out_pos = 0
        self._out_len = 0
        self._offset = 0

    def seek(self, offset, whence=io.SEEK_SET):
        if whence == io.SEEK_SET:
            target = offset
        elif whence == io.SEEK_CUR:
            target = self._offset + offset
        elif whence == io.SEEK_END:
            while self._fill():
                self._offset += self._out_len
                self._out_pos = self._out_len
            target = self._offset + offset
        else:
            raise ValueError(f"Invalid value for whence: {whence}")
        if target < 0:
            raise ValueError(f"Negative seek position {target}")
        if target < self._offset:
            buf_start = self._offset - self._out_pos
            if target >= buf_start:
                self._out_pos = target - buf_start
                self._offset = target
                return target
            self._rewind()
        skip = target - self._offset
        while skip > 0:
            avail = self._out_len - self._out_pos
            if not avail:
                if not self._fill():
                    break
                avail = self._out_len
            take = skip if skip < avail else avail
            self._out_pos += take
            self._offset += take
            skip -= take
        return self._offset

    def hash_exact(self, digest, size):
        remaining = size
        while remaining:
            avail = self._out_len - self._out_pos
            if not avail:
                if not self._fill():
                    import tarfile
                    raise tarfile.ReadError("unexpected end of data")
                avail = self._out_len
            take = remaining if remaining < avail else avail
            end = self._out_pos + take
            digest.update(self._out_view[self._out_pos:end])
            self._out_pos = end
            self._offset += take
            remaining -= take

    def skip_exact(self, size):
        remaining = size
        while remaining:
            avail = self._out_len - self._out_pos
            if not avail:
                if not self._fill():
                    import tarfile
                    raise tarfile.ReadError("unexpected end of data")
                avail = self._out_len
            take = remaining if remaining < avail else avail
            self._out_pos += take
            self._offset += take
            remaining -= take

    def verify_trailing_zeros(self):
        if self._out_pos < self._out_len:
            if self._out[self._out_pos:].strip(b"\0"):
                raise ValueError("Unexpected data after the last archive receipt")
            self._offset += self._out_len - self._out_pos
            self._out_pos = self._out_len
        while self._fill():
            if self._out.strip(b"\0"):
                raise ValueError("Unexpected data after the last archive receipt")
            self._offset += self._out_len
            self._out_pos = self._out_len


def _parse_octal(field):
    b0 = field[0]
    if b0 == 0o200 or b0 == 0o377:
        return None
    nul = field.find(0)
    if nul != -1:
        field = field[:nul]
    if not field or field.isspace():
        return 0
    try:
        return int(field, 8)
    except ValueError:
        return None


def _valid_tar_checksum(buf, expected):
    if expected == sum(buf) - sum(buf[148:156]) + 256:
        return True
    return expected == 256 + sum(struct.unpack_from("148b8x356b", buf))


def _nts_utf8(field):
    nul = field.find(0)
    if nul != -1:
        field = field[:nul]
    return field.decode("utf-8", "surrogateescape")


def _try_fast_header(source):
    """Parse a standard regular-file tar header (with optional per-file PAX header).

    Returns (name, size) for a regular file, (None, None) on clean tar EOF,
    or False if the header requires fallback to stdlib tarfile.TarFile.
    """
    start = source.tell()
    buf = source.read(_BLOCKSIZE)
    if not buf or buf == _ZERO_BLOCK:
        return None, None
    if len(buf) != _BLOCKSIZE:
        source.seek(start)
        return False

    pax_path = None
    pax_size = None
    typeflag = buf[156]

    if typeflag == 120:  # b"x" (XHDTYPE)
        chksum = _parse_octal(buf[148:156])
        if chksum is None or not _valid_tar_checksum(buf, chksum):
            source.seek(start)
            return False
        pax_len = _parse_octal(buf[124:136])
        if pax_len is None or pax_len < 0:
            source.seek(start)
            return False
        padded = (pax_len + 511) & ~511
        pax_buf = source.read(padded)
        if len(pax_buf) != padded or (pax_len < padded and pax_buf[pax_len:].strip(b"\0")):
            source.seek(start)
            return False
        pos = 0
        while pos < pax_len and pax_buf[pos] != 0:
            sp = pax_buf.find(32, pos)
            if sp <= pos:
                source.seek(start)
                return False
            len_bytes = pax_buf[pos:sp]
            if not len_bytes.isdigit():
                source.seek(start)
                return False
            rec_len = int(len_bytes)
            if rec_len < 5 or pos + rec_len > pax_len:
                source.seek(start)
                return False
            end = pos + rec_len - 1
            if pax_buf[end] != 10:
                source.seek(start)
                return False
            eq = pax_buf.find(61, sp + 1, end)
            if eq <= sp + 1:
                source.seek(start)
                return False
            kw = pax_buf[sp + 1:eq]
            if kw == b"path":
                val = pax_buf[eq + 1:end]
                if val.endswith(b"/"):
                    source.seek(start)
                    return False
                try:
                    pax_path = val.decode("utf-8", "strict")
                except UnicodeDecodeError:
                    source.seek(start)
                    return False
            elif kw == b"size":
                try:
                    pax_size = int(pax_buf[eq + 1:end])
                except ValueError:
                    source.seek(start)
                    return False
            elif kw == b"hdrcharset" or kw.startswith(b"GNU.sparse."):
                source.seek(start)
                return False
            pos += rec_len

        buf = source.read(_BLOCKSIZE)
        if len(buf) != _BLOCKSIZE or buf == _ZERO_BLOCK:
            source.seek(start)
            return False
        typeflag = buf[156]

    if typeflag != 48 and typeflag != 0:  # b"0" (REGTYPE) or b"\0" (AREGTYPE)
        source.seek(start)
        return False

    chksum = _parse_octal(buf[148:156])
    if chksum is None or not _valid_tar_checksum(buf, chksum):
        source.seek(start)
        return False

    size = _parse_octal(buf[124:136]) if pax_size is None else pax_size
    if size is None or size < 0:
        source.seek(start)
        return False

    if pax_path is not None:
        name = pax_path
    else:
        name = _nts_utf8(buf[0:100])
        if typeflag == 0 and name.endswith("/"):
            source.seek(start)
            return False
        if buf[345]:
            prefix = _nts_utf8(buf[345:500])
            if prefix:
                name = prefix + "/" + name

    return name, size


def ledger_entries(pairs):
    entries = {}
    match_sha = _SHA256_FULLMATCH
    for name, digest in pairs:
        if name in entries or name == "ledger.json":
            raise ValueError(f"Invalid or duplicate receipt path {name!r}")
        parts = name.split("/")
        if "" in parts or "." in parts or ".." in parts:
            raise ValueError(f"Invalid or duplicate receipt path {name!r}")
        if not isinstance(digest, str) or not match_sha(digest):
            raise ValueError(f"Invalid SHA-256 for {name}")
        entries[name] = digest
    return entries


def parse_ledger(data, expected):
    if hashlib.sha256(data).hexdigest() != expected:
        raise ValueError("Ledger differs from the supplied SHA-256")
    entries = json.loads(data, object_pairs_hook=ledger_entries)
    if not isinstance(entries, dict) or not entries:
        raise ValueError("Expected a nonempty receipt ledger")
    return entries


def first_ledger(stream, members, expected):
    first = next(members, None)
    if first is None or first.name != "ledger.json" or not first.isfile():
        raise ValueError("The first archive member must be the receipt ledger")
    with stream.extractfile(first) as body:
        return parse_ledger(body.read(), expected)


def load_ledger(path, expected):
    """Load an authenticated loose ledger or the first member of a benchmark archive."""
    with open(path, "rb") as source:
        if source.peek(2).startswith(b"\x1f\x8b"):
            import tarfile
            try:
                with tarfile.open(fileobj=source, mode="r:gz") as stream:
                    return first_ledger(stream, iter(stream), expected)
            except (tarfile.TarError, EOFError, OSError, zlib.error) as exc:
                raise ValueError("Unreadable archived receipt ledger") from exc
        return parse_ledger(source.read(), expected)


def _verify_remaining_tarfile(source, remaining):
    """Fallback to stdlib tarfile.TarFile for sparse, GNU longname, or non-standard headers."""
    import tarfile

    with tarfile.open(fileobj=source, mode="r:") as stream:
        for member in iter(stream.next, None):
            stream.members.clear()
            if member.name not in remaining or not member.isfile():
                raise ValueError(f"Unexpected or duplicate archive member {member.name!r}")
            digest = hashlib.sha256()
            if member.sparse is None and source.tell() == member.offset_data:
                source.hash_exact(digest, member.size)
            else:
                with stream.extractfile(member) as body:
                    for block in iter(lambda: body.read(256 * 1024), b""):
                        digest.update(block)
            if digest.hexdigest() != remaining.pop(member.name):
                raise ValueError(f"Changed receipt {member.name!r}")
            if not remaining:
                break
            if member.sparse is None:
                pad = -member.size % _BLOCKSIZE
                if pad:
                    source.skip_exact(pad)


def verify(archive, expected):
    with _GzipStream(archive) as source:
        first = _try_fast_header(source)
        if first is False:
            import tarfile
            with tarfile.open(fileobj=source, mode="r:") as stream:
                members = iter(stream.next, None)
                remaining = first_ledger(stream, members, expected)
                count = len(remaining)
                for member in members:
                    stream.members.clear()
                    if member.name not in remaining or not member.isfile():
                        raise ValueError(f"Unexpected or duplicate archive member {member.name!r}")
                    digest = hashlib.sha256()
                    with stream.extractfile(member) as body:
                        for block in iter(lambda: body.read(256 * 1024), b""):
                            digest.update(block)
                    if digest.hexdigest() != remaining.pop(member.name):
                        raise ValueError(f"Changed receipt {member.name!r}")
                    if not remaining:
                        break
        else:
            first_name, first_size = first
            if first_name != "ledger.json":
                raise ValueError("The first archive member must be the receipt ledger")
            remaining = parse_ledger(source.read_exact(first_size), expected)
            count = len(remaining)
            pad = -first_size % _BLOCKSIZE
            if pad:
                source.skip_exact(pad)
            sha256 = hashlib.sha256
            while remaining:
                parsed = _try_fast_header(source)
                if parsed is False:
                    _verify_remaining_tarfile(source, remaining)
                    break
                name, size = parsed
                if name is None:
                    break
                if name not in remaining:
                    raise ValueError(f"Unexpected or duplicate archive member {name!r}")
                digest = sha256()
                source.hash_exact(digest, size)
                if digest.hexdigest() != remaining.pop(name):
                    raise ValueError(f"Changed receipt {name!r}")
                if not remaining:
                    break
                pad = -size % _BLOCKSIZE
                if pad:
                    source.skip_exact(pad)

        if remaining:
            raise ValueError(f"Missing receipt {next(iter(remaining))!r}")
        # The tar reader can stop before gzip checks the CRC and byte count.
        # Only padding may follow the last authenticated member.
        padding = -source.tell() % _BLOCKSIZE
        if source.read(padding) != bytes(padding):
            raise ValueError("Invalid padding after the last archive receipt")
        source.verify_trailing_zeros()
    return count


def main():
    if len(sys.argv) == 3 and not sys.argv[1].startswith("-") and not sys.argv[2].startswith("-"):
        archive = sys.argv[1]
        ledger_sha256 = sys.argv[2]
    else:
        import argparse
        from pathlib import Path

        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("archive", type=Path)
        parser.add_argument("ledger_sha256", help="Digest recorded independently of the archive")
        args = parser.parse_args()
        archive, ledger_sha256 = args.archive, args.ledger_sha256
    try:
        count = verify(archive, ledger_sha256)
    except (OSError, EOFError, ValueError, zlib.error) as exc:
        print(f"Archive verification failed: {exc}", file=sys.stderr)
        return 1
    except Exception as exc:
        tarfile_mod = sys.modules.get("tarfile")
        if tarfile_mod is not None and isinstance(exc, tarfile_mod.TarError):
            print(f"Archive verification failed: {exc}", file=sys.stderr)
            return 1
        raise
    print(f"Verified {count} archived receipts")
    return 0


if __name__ == "__main__":
    sys.exit(main())
