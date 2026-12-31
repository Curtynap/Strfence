"""Python bindings for strfence: strict UTF-8/UTF-16 clamping, previews, chunking, streaming, and wire budgets."""

import sys

from . import _strfence
from ._strfence import (
    BufferTooSmallError,
    CStrWriteResult,
    CharacterTooWideError,
    ChunkError,
    ChunkIterator,
    ClampResult,
    CsvClampResult,
    CsvWriteResult,
    EscapedClampResult,
    EscapedWriteResult,
    NulSanitizedClampResult,
    NulSanitizedWriteResult,
    StreamChunker,
    StreamClamper,
    StreamFinishedError,
    StrfenceError,
    StrfenceUtf8Error,
    UrlClampResult,
    UrlWriteResult,
    Utf8StreamValidator,
    Utf16ClampResult,
    ZeroLimitError,
    chunk,
    csv,
    cstr,
    hygiene,
    json,
    preview,
    truncate,
    truncate_for_suffix,
    url,
    utf16,
    xml,
)

__version__ = "0.0.4"

_SUBMODULES = {
    "preview": preview,
    "utf16": utf16,
    "json": json,
    "csv": csv,
    "url": url,
    "xml": xml,
    "cstr": cstr,
    "hygiene": hygiene,
}

for _name, _mod in _SUBMODULES.items():
    sys.modules[f"{__name__}.{_name}"] = _mod

__all__ = [
    "__version__",
    "BufferTooSmallError",
    "CStrWriteResult",
    "CharacterTooWideError",
    "ChunkError",
    "ChunkIterator",
    "ClampResult",
    "CsvClampResult",
    "CsvWriteResult",
    "EscapedClampResult",
    "EscapedWriteResult",
    "NulSanitizedClampResult",
    "NulSanitizedWriteResult",
    "StreamChunker",
    "StreamClamper",
    "StreamFinishedError",
    "StrfenceError",
    "StrfenceUtf8Error",
    "UrlClampResult",
    "UrlWriteResult",
    "Utf8StreamValidator",
    "Utf16ClampResult",
    "ZeroLimitError",
    "chunk",
    "csv",
    "cstr",
    "hygiene",
    "json",
    "preview",
    "truncate",
    "truncate_for_suffix",
    "url",
    "utf16",
    "xml",
]
