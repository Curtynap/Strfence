"""Keep the C smoke driver portable, the header's in-place storage macros MSVC-safe, every header
declaration and struct field documented with the unit of every length and budget parameter, every
name a header comment mentions declared, and the CI C-FFI steps honest."""
import collections
import contextlib
import io
from pathlib import Path
import re
import tempfile
import types
import unittest
from unittest import mock

import c_smoke

REPO = Path(__file__).resolve().parent.parent

# A `strfence_*` function declaration at the start of a header line: the pattern finds every
# export of `bindings/c/include/strfence.h`, including the three handle-returning constructors.
DECLARATION_RE = re.compile(
    r"^(StrfenceStatus|const char \*|void|size_t|StrfenceUtf8Validator \*|StrfenceStreamClamper \*"
    r"|StrfenceStreamChunker \*)\s*\*?strfence_\w+\s*\("
)
STRUCT_START_RE = re.compile(r"^\s*typedef\s+struct\s+Strfence\w+\s*\{")
COMMENT_PREFIXES = ("/*", "*", "//")


def doc_block_above(lines, index):
    """Return the index of the opening line of the comment block directly above ``lines[index]``,
    or None when the nearest non-blank line does not end a comment block.

    Walks up from that line through the contiguous block to its first line starting with ``/*``.
    """
    nearest = index - 1
    if nearest < 0 or not lines[nearest].strip() or not lines[nearest].rstrip().endswith("*/"):
        return None
    start = nearest
    while start > 0 and lines[start].strip() and not lines[start].lstrip().startswith("/*"):
        start -= 1
    if not lines[start].lstrip().startswith("/*"):
        return None
    return start


def _lacks_own_doc(lines, index, previous_close):
    """Return whether the item at ``lines[index]`` has no ``/** */`` block of its own above it:
    no comment, a plain ``/* */`` or banner comment, or a block shared with the previous item
    (one that opens at or above the line of that item's closing ``;``)."""
    start = doc_block_above(lines, index)
    if start is None or not lines[start].lstrip().startswith("/**"):
        return True
    return previous_close is not None and start <= previous_close


def declaration_indices(header_text):
    """Return the 0-based indices of the ``strfence_*`` declaration lines in ``header_text``."""
    return [index for index, line in enumerate(header_text.split("\n")) if DECLARATION_RE.match(line)]


def declaration_spans(lines):
    """Return ``(index, close)`` for every ``strfence_*`` declaration in ``lines``: the line
    holding its name and the line holding its closing ``;``."""
    spans = []
    for index in declaration_indices("\n".join(lines)):
        close = index
        while close < len(lines) and ";" not in lines[close]:
            close += 1
        spans.append((index, close))
    return spans


def declarations_without_doc(header_text):
    """Return the 1-based line numbers of the ``strfence_*`` declarations in ``header_text``
    that lack a ``/** */`` doc block of their own."""
    lines = header_text.split("\n")
    missing = []
    previous_close = None
    for index, close in declaration_spans(lines):
        if _lacks_own_doc(lines, index, previous_close):
            missing.append(index + 1)
        previous_close = close
    return missing


def fields_without_doc(header_text):
    """Return the 1-based line numbers of the struct fields in ``header_text`` that lack a
    ``/** */`` doc block directly above them; a trailing comment on the field is not accepted.

    A field starts at the first non-blank, non-comment line of a ``typedef struct Strfence... {``
    body that does not continue the previous field (which may span lines up to its ``;``).
    """
    lines = header_text.split("\n")
    missing = []
    index = 0
    while index < len(lines):
        if not STRUCT_START_RE.match(lines[index]):
            index += 1
            continue
        index += 1
        previous_close = None
        field_start = None
        while index < len(lines) and not lines[index].lstrip().startswith("}"):
            stripped = lines[index].strip()
            if stripped and not stripped.startswith(COMMENT_PREFIXES):
                if field_start is None:
                    if _lacks_own_doc(lines, index, previous_close):
                        missing.append(index + 1)
                    field_start = index
                if ";" in lines[index]:
                    previous_close = field_start
                    field_start = None
            index += 1
        index += 1
    return missing


# Parameters whose unit every doc must state: byte lengths and the max_* budgets.
UNIT_PARAMETER_RE = re.compile(r"(?:_len$|^max_)")
# A unit clause: after the backticked parameter, a linking or counting verb and, within three
# words, the unit noun ("`input_len` is UTF-8 bytes", "`max_chars` counts Unicode scalar
# values", "`max_units` counts UTF-16 code units"). Naming the parameter is not enough.
UNIT_CLAUSE_RE = re.compile(
    r"\b(?:is|are|counts?|as)\s+(?:the\s+)?(?:[A-Za-z0-9+/\-]+\s+){0,3}?"
    r"(?:bytes?|code units?|lines?|scalars?|scalar values?|code points?)\b"
)


def doc_block_text(lines, start, index):
    """Return the prose of the comment block spanning ``lines[start:index]`` without its
    ``/** ... */`` delimiters and leading asterisks."""
    prose = []
    for offset, line in enumerate(lines[start:index]):
        line = line.strip()
        if offset == 0:
            line = re.sub(r"^/\*\*?", "", line)
        line = re.sub(r"\*/$", "", line).strip()
        line = re.sub(r"^\*(?!/)", "", line).strip()
        prose.append(line)
    return " ".join(part for part in prose if part)


def parameter_names(declaration_text):
    """Return the parameter names of the declaration whose text is ``declaration_text``."""
    body = declaration_text.split("(", 1)[1].rsplit(")", 1)[0]
    body = re.sub(r"/\*.*?\*/", "", body, flags=re.S)
    names = []
    for parameter in body.split(","):
        parameter = parameter.strip()
        if parameter and parameter != "void":
            names.append(re.findall(r"[A-Za-z_]\w*", parameter)[-1])
    return names


def _states_unit(doc, parameter):
    """Return whether some clause of ``doc`` states the unit of ``parameter`` after naming it."""
    mention = re.compile(r"[`*>]" + re.escape(parameter) + "`")
    for clause in re.split(r"[.;]", doc):
        for found in mention.finditer(clause):
            if UNIT_CLAUSE_RE.search(clause[found.end():]):
                return True
    return False


def parameters_without_unit(header_text):
    """Return ``(line, parameter)`` pairs for every ``*_len`` / ``max_*`` parameter of a
    ``strfence_*`` declaration in ``header_text`` whose own doc block states no unit for it."""
    lines = header_text.split("\n")
    missing = []
    for index, close in declaration_spans(lines):
        start = doc_block_above(lines, index)
        doc = "" if start is None else doc_block_text(lines, start, index)
        for parameter in parameter_names(" ".join(lines[index:close + 1])):
            if UNIT_PARAMETER_RE.search(parameter) and not _states_unit(doc, parameter):
                missing.append((index + 1, parameter))
    return missing


COMMENT_RE = re.compile(r"/\*(.*?)\*/", re.S)
# A header name as prose writes it: a concrete identifier (`strfence_json_writer_init`,
# `StrfenceStatus`, `STRFENCE_WRITER_SIZE`) or a form with `*` or `<placeholder>` parts
# (`strfence_*_sizeof`, `strfence_<kind>_writer_init`, `Strfence<Kind>Writer`). Rust paths
# (`strfence::hygiene`), file names (`strfence.h`) and the project name do not match.
HEADER_NAME_RE = re.compile(r"(?<!\w)(?:strfence_|STRFENCE_|Strfence(?=[A-Z<*]))(?:\w|\*|<\w+>)*")
WILDCARD_RE = re.compile(r"\*|<\w+>")


def undeclared_comment_names(header_text):
    """Return ``(line, name)`` pairs for every header name mentioned in a comment of
    ``header_text`` that its code does not declare. A wildcard or placeholder form passes when
    at least one declared name has that shape."""
    code = COMMENT_RE.sub(" ", header_text)
    declared = {name for name in HEADER_NAME_RE.findall(code) if not WILDCARD_RE.search(name)}
    undeclared = []
    for comment in COMMENT_RE.finditer(header_text):
        for found in HEADER_NAME_RE.finditer(comment.group(1)):
            name = found.group()
            if WILDCARD_RE.search(name):
                shape = re.compile(r"\w*".join(re.escape(part) for part in WILDCARD_RE.split(name)))
                known = any(shape.fullmatch(candidate) for candidate in declared)
            else:
                known = name in declared
            if not known:
                line = header_text.count("\n", 0, comment.start(1) + found.start()) + 1
                undeclared.append((line, name))
    return undeclared


def flowing_text(text):
    """Return ``text`` on one line, without the `*` that starts each line of a C comment block."""
    return " ".join(re.sub(r"(?m)^\s*\*(?!/)", " ", text).split())


def c_block_names(block):
    """Return ``(declared, uses)`` for the fenced C ``block``: the variables it declares, in
    order, and how often every identifier occurs outside comments."""
    code = COMMENT_RE.sub(" ", block)
    declared = re.findall(r"^(?:Strfence\w+ \*?|uint8_t |STRFENCE_\w+_STORAGE\()(\w+)", code, re.MULTILINE)
    uses = collections.Counter(re.findall(r"[A-Za-z_]\w*", code))
    return declared, uses


class SmokeDriverTests(unittest.TestCase):
    def test_static_library_and_executable_names_follow_the_platform(self):
        self.assertEqual(c_smoke.static_library("darwin").name, "libstrfence_ffi.a")
        self.assertEqual(c_smoke.static_library("linux").name, "libstrfence_ffi.a")
        self.assertEqual(c_smoke.static_library("win32").name, "strfence_ffi.lib")
        self.assertEqual(c_smoke.smoke_executable("c_smoke", "cygwin").name, "c_smoke.exe")
        self.assertEqual(c_smoke.smoke_executable("c_smoke", "linux").name, "c_smoke")

    def test_posix_command_is_strict_c11_with_warnings_as_errors(self):
        command = c_smoke.posix_command("src.c", "lib.a", "include", "out/c_smoke")
        self.assertEqual(command[0], "cc")
        for flag in ("-std=c11", "-Wall", "-Wextra", "-Wpedantic", "-Werror", "-Iinclude", "-lpthread", "-ldl", "-lm", "-oout/c_smoke"):
            self.assertIn(flag, command)
        self.assertLess(command.index("src.c"), command.index("lib.a"), "sources precede the static library")
        self.assertNotIn("-cmp -s", " ".join(command))

    def test_posix_command_accepts_another_compiler_and_sanitizer_flags(self):
        command = c_smoke.posix_command(
            "src.c", "lib.a", "include", "out/c_smoke",
            compiler="clang", extra_flags=["-fsanitize=undefined", "-fno-sanitize-recover=all"],
        )
        self.assertEqual(command[:2], ["clang", "-std=c11"])
        self.assertEqual(
            command[6:10],
            ["-fsanitize=undefined", "-fno-sanitize-recover=all", "-Iinclude", "src.c"],
            "extra flags sit between the warning flags and the include path",
        )
        self.assertEqual(command[-1], "-oout/c_smoke")

    def test_standard_command_compiles_c_modes_through_the_c_compiler(self):
        command = c_smoke.standard_command("src.c", "lib.a", "include", "out/s", "c", "c99")
        self.assertEqual(command[:2], ["cc", "-std=c99"])
        self.assertEqual(
            command,
            ["cc", "-std=c99", "-Wall", "-Wextra", "-Wpedantic", "-Werror", "-Iinclude", "src.c",
             "lib.a", "-lpthread", "-ldl", "-lm", "-oout/s"],
        )
        command = c_smoke.standard_command(
            "src.c", "lib.a", "include", "out/s", "c", "c17",
            compiler="clang", extra_flags=["-fsanitize=undefined"],
        )
        self.assertEqual(
            command[6:10],
            ["-fsanitize=undefined", "-Iinclude", "src.c", "lib.a"],
            "extra flags sit between the warning flags and the include path, like posix_command",
        )
        with self.assertRaises(ValueError):
            c_smoke.standard_command("src.c", "lib.a", "include", "out/s", "rust", "2018")

    def test_standard_command_links_cxx_modes_with_both_x_tokens(self):
        self.assertEqual(
            c_smoke.standard_command("src.c", "lib.a", "include", "out/s", "c++", "c++17"),
            ["c++", "-std=c++17", "-Wall", "-Wextra", "-Wpedantic", "-Werror", "-Iinclude",
             "-x", "c++", "src.c", "-x", "none", "lib.a", "-lpthread", "-ldl", "-lm", "-oout/s"],
        )
        command = c_smoke.standard_command(
            "src.c", "lib.a", "include", "out/s", "c++", "c++20",
            cxx_compiler="clang++", extra_flags=["-fsanitize=undefined"],
        )
        self.assertEqual(command[:2], ["clang++", "-std=c++20"])
        self.assertEqual(command[7:14], ["-Iinclude", "-x", "c++", "src.c", "-x", "none", "lib.a"])

    def test_standards_matrix_is_c99_c17_cxx17_and_cxx20_without_msvc_c99(self):
        self.assertEqual(
            c_smoke.STANDARDS, (("c", "c99"), ("c", "c17"), ("c++", "c++17"), ("c++", "c++20"))
        )
        self.assertEqual(c_smoke.MSVC_STANDARDS, (("c", "c17"), ("c++", "c++17"), ("c++", "c++20")))

    def test_standard_executable_sits_beside_the_default_one(self):
        self.assertEqual(c_smoke.standard_executable(Path("out") / "c_smoke", "c99"), Path("out") / "c_smoke_c99")
        self.assertEqual(
            c_smoke.standard_executable(Path("out") / "c_smoke.exe", "c++20"),
            Path("out") / "c_smoke_c++20.exe",
        )
        self.assertEqual(
            c_smoke.standard_executable("out/c_smoke", "c99").name,
            c_smoke.smoke_executable("c_smoke_c99").name,
        )

    def test_native_static_libs_parsing_accepts_gnu_and_msvc_spellings(self):
        gnu = "note: native-static-libs: -lbcrypt -lws2_32 -luserenv -lntdll\nnote: other"
        self.assertEqual(
            c_smoke.parse_native_static_libs(gnu),
            ["bcrypt.lib", "ws2_32.lib", "userenv.lib", "ntdll.lib"],
        )
        msvc = "   = note: native-static-libs: kernel32.lib ws2_32.lib advapi32.lib bcrypt.lib userenv.lib NTDLL.LIB ws2_32.lib"
        self.assertEqual(
            c_smoke.parse_native_static_libs(msvc),
            ["kernel32.lib", "ws2_32.lib", "advapi32.lib", "bcrypt.lib", "userenv.lib", "NTDLL.LIB"],
        )
        noisy = "note: link args: -L/usr/lib -framework Security -Wl,-rpath,/x\nnote: native-static-libs: -lm"
        self.assertEqual(c_smoke.parse_native_static_libs(noisy), ["m.lib"])
        self.assertEqual(c_smoke.parse_native_static_libs("no notes here"), [])

    def test_msvc_batch_enters_developer_environment_and_fails_closed(self):
        script = c_smoke.msvc_batch(
            "tests/c_smoke.c", "strfence_ffi.lib", "include", "out/c_smoke.exe",
            r"C:\VS\VC\Auxiliary\Build\vcvars64.bat", ["ws2_32.lib", "bcrypt.lib"],
        )
        self.assertIn('call "C:\\VS\\VC\\Auxiliary\\Build\\vcvars64.bat"', script)
        self.assertIn("if errorlevel 1 exit /b 1", script)
        self.assertIn("/std:c11 /W4 /WX /MD", script)
        self.assertIn('"tests/c_smoke.c" "strfence_ffi.lib" ws2_32.lib bcrypt.lib', script)
        self.assertIn('/Fe:"out/c_smoke.exe"', script)
        self.assertTrue(script.endswith("if errorlevel 1 exit /b 1"))

    def test_msvc_batch_builds_the_standards_matrix_without_c99(self):
        script = c_smoke.msvc_batch(
            "tests/c_smoke.c", "strfence_ffi.lib", "include", "out/c_smoke.exe",
            r"C:\VS\VC\Auxiliary\Build\vcvars64.bat", ["ws2_32.lib"],
        )
        lines = script.split("\n")
        compiles = [line for line in lines if line.startswith("cl ")]
        self.assertEqual(len(compiles), 4, "C11 plus the three MSVC standards")
        self.assertTrue(compiles[0].startswith("cl /nologo /std:c11 /W4 /WX /MD "), "C11 stays the first build")
        self.assertIn("/std:c17 /W4 /WX /MD", script)
        self.assertNotIn("c99", script.lower(), "MSVC has no C99 mode, so C99 stays POSIX-only")
        # cl treats a .c file as C regardless of /std:c++*. /Tp names the one source to compile as
        # C++; /TP would make cl parse the libraries as C++ source too.
        for line, standard in zip(compiles[2:], ("c++17", "c++20")):
            self.assertTrue(line.startswith(f"cl /nologo /EHsc /std:{standard} /W4 /WX /MD "), line)
            self.assertIn(' /Tp"tests/c_smoke.c" "strfence_ffi.lib" ws2_32.lib ', line)
        self.assertNotIn("/TP", script)
        for standard, target in (("c17", "out/c_smoke_c17.exe"), ("c++17", "out/c_smoke_c++17.exe"), ("c++20", "out/c_smoke_c++20.exe")):
            self.assertIn(f'/Fe:"{target}"', script)
        self.assertIn('"tests/c_smoke.c" "strfence_ffi.lib" ws2_32.lib', script)
        # Every compile is followed by the fail-closed guard, so the script still ends with it.
        for index, line in enumerate(lines):
            if line.startswith("cl "):
                self.assertEqual(lines[index + 1], "if errorlevel 1 exit /b 1")
        self.assertTrue(script.endswith("if errorlevel 1 exit /b 1"))
        self.assertEqual(
            c_smoke.msvc_batch("s.c", "l.lib", "i", "o.exe", "v.bat", [], standards=()).split("\n"),
            ["@echo off", 'call "v.bat"', "if errorlevel 1 exit /b 1",
             'cl /nologo /std:c11 /W4 /WX /MD /I"i" "s.c" "l.lib" /Fe:"o.exe"', "if errorlevel 1 exit /b 1"],
        )

    def test_vswhere_path_and_installation_lookup(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.assertIsNone(c_smoke.vswhere_path(str(root)))
            vswhere = root / c_smoke.VSWHERE_RELATIVE
            vswhere.parent.mkdir(parents=True)
            vswhere.write_bytes(b"")
            self.assertEqual(c_smoke.vswhere_path(str(root)), vswhere)

        completed = mock.Mock(returncode=0, stdout="C:\\Program Files\\Microsoft Visual Studio\\2022\\Enterprise\n")
        with mock.patch.object(c_smoke.subprocess, "run", return_value=completed) as run:
            self.assertEqual(
                str(c_smoke.vs_installation_path("vswhere.exe")),
                r"C:\Program Files\Microsoft Visual Studio\2022\Enterprise",
            )
        self.assertEqual(run.call_args.args[0][1], "-latest")
        failed = mock.Mock(returncode=1, stdout="")
        with mock.patch.object(c_smoke.subprocess, "run", return_value=failed):
            self.assertIsNone(c_smoke.vs_installation_path("vswhere.exe"))

    def test_run_batch_writes_the_script_and_reports_the_cmd_exit_status(self):
        with tempfile.TemporaryDirectory() as tmp:
            workdir = Path(tmp) / "out"
            completed = mock.Mock(returncode=3)
            with mock.patch.object(c_smoke.subprocess, "run", return_value=completed) as run:
                self.assertEqual(c_smoke.run_batch("@echo off\nexit /b 3\n", workdir), 3)
            batch = workdir / "build_smoke.bat"
            self.assertEqual(batch.read_text(encoding="ascii"), "@echo off\nexit /b 3\n")
            self.assertEqual(run.call_args.args[0], ["cmd", "/c", str(batch)])
            self.assertEqual(run.call_args.kwargs["cwd"], workdir)

    def test_native_static_libs_output_runs_cargo_rustc_with_the_print_flag(self):
        completed = mock.Mock(returncode=0, stdout="", stderr="note: native-static-libs: -lm\n")
        with mock.patch.object(c_smoke.subprocess, "run", return_value=completed) as run:
            self.assertEqual(
                c_smoke.cargo_native_static_libs_output("bindings/c/Cargo.toml", "1.85.0"), completed.stderr
            )
        command = run.call_args.args[0]
        self.assertEqual(command[:4], ["cargo", "rustc", "--release", "--offline"])
        self.assertEqual(command[-3:], ["--", "--print", "native-static-libs"])
        self.assertIn("--manifest-path", command)
        self.assertIn("bindings/c/Cargo.toml", command)
        self.assertEqual(run.call_args.kwargs["env"]["RUSTUP_TOOLCHAIN"], "1.85.0")
        failed = mock.Mock(returncode=101, stdout="", stderr="error")
        with mock.patch.object(c_smoke.subprocess, "run", return_value=failed):
            with self.assertRaises(RuntimeError):
                c_smoke.cargo_native_static_libs_output("bindings/c/Cargo.toml")


SYNTHETIC_HEADER = """\
/**
 * Multi-line doc block, opened on its own line.
 */
StrfenceStatus strfence_documented(void);

/* -------------------------------------------------------------------------- */
/* Section banner                                                              */
/* -------------------------------------------------------------------------- */
StrfenceStatus strfence_under_banner(void);

/*
 * Plain multi-line comment: not a doc block.
 */
StrfenceStatus strfence_under_plain(void);

StrfenceStatus strfence_bare(void);

/** One doc block shared by two declarations. */
StrfenceUtf8Validator *strfence_utf8_validator_new(void);
StrfenceStatus strfence_shares_the_doc(void);

/** Owned by the multi-line declaration below it, not by the one after. */
StrfenceStatus strfence_with_trailing_comment(
    void ); /* trailing block that reaches the next declaration
 */
StrfenceStatus strfence_after_trailing_block(void);

/** Clamps `input` within `max_bytes`. `input_len` and `max_bytes` are UTF-8 bytes. */
StrfenceStatus strfence_with_units(const uint8_t *input, size_t input_len, size_t max_bytes);

/** Clamps `input` within `max_bytes` but never says what `input_len` counts. */
StrfenceStatus strfence_unitless(const uint8_t *input, size_t input_len, size_t max_bytes);

/** `input_len` is the UTF-8 byte length of `input`; the cap stays unexplained. */
StrfenceStatus strfence_cap_unitless(const uint8_t *input, size_t input_len, size_t max_bytes);

/** Result struct. */
typedef struct StrfenceExample {
    /** Documented field. */
    size_t documented;
    size_t bare_field;
    size_t trailing_field; /** trailing comment, not accepted */
    /**
     * Multi-line field doc.
     */
    bool also_documented;
} StrfenceExample;
"""

class HeaderContractTests(unittest.TestCase):
    """MSVC's preprocessor only accepts a number token inside `__declspec(align(...))`, so the
    storage macros must reach it through plain integer literals, never cast expressions."""

    HEADER = (REPO / "bindings/c/include/strfence.h").read_text(encoding="utf-8")
    README = (REPO / "bindings/c/README.md").read_text(encoding="utf-8")

    def test_storage_macros_pass_plain_literals_to_the_alignment_specifier(self):
        joined = self.HEADER.replace("\\\n", " ")
        defines = {}
        for name, body in re.findall(r"^#define\s+(\w+)(?:\([^)]*\))?\s*(.*)$", joined, re.MULTILINE):
            defines[name] = body.strip()
        for kind in ("UTF8_VALIDATOR", "STREAM_CLAMPER", "STREAM_CHUNKER", "WRITER"):
            size = defines[f"STRFENCE_{kind}_SIZE_LITERAL"]
            alignment = defines[f"STRFENCE_{kind}_ALIGN_LITERAL"]
            with self.subTest(kind=kind):
                self.assertRegex(size, r"^\d+$", "size literal must be a plain decimal integer")
                self.assertRegex(alignment, r"^\d+$", "align literal must be a plain decimal integer")
                storage = defines[f"STRFENCE_{kind}_STORAGE"].split()
                self.assertEqual(
                    storage,
                    ["STRFENCE_ALIGNED_STORAGE(name,", f"STRFENCE_{kind}_SIZE_LITERAL,",
                     f"STRFENCE_{kind}_ALIGN_LITERAL)"],
                    "the storage macro must forward only the _LITERAL forms",
                )
                self.assertEqual(
                    defines[f"STRFENCE_{kind}_SIZE"].replace(" ", ""),
                    f"((size_t)STRFENCE_{kind}_SIZE_LITERAL)",
                )
                self.assertEqual(
                    defines[f"STRFENCE_{kind}_ALIGN"].replace(" ", ""),
                    f"((size_t)STRFENCE_{kind}_ALIGN_LITERAL)",
                )
        self.assertNotIn("STRFENCE_ALIGNED(align)", self.HEADER)

    def test_every_declaration_has_a_doc_comment(self):
        self.assertEqual(declarations_without_doc(self.HEADER), [])
        # The pattern must keep finding every export, or the guard would pass vacuously.
        without_comments = re.sub(r"/\*.*?\*/", "", self.HEADER, flags=re.S)
        self.assertEqual(
            len(re.findall(r"\bstrfence_\w+\s*\(", without_comments)),
            len(declaration_indices(self.HEADER)),
        )
        self.assertGreaterEqual(len(declaration_indices(self.HEADER)), 156)

    def test_every_struct_field_has_a_doc_comment(self):
        self.assertEqual(fields_without_doc(self.HEADER), [])
        structs = [line for line in self.HEADER.split("\n") if STRUCT_START_RE.match(line)]
        self.assertGreaterEqual(len(structs), 25, "the field scan must still see every struct")

    def test_guard_rejects_banner_and_plain_comments(self):
        lines = SYNTHETIC_HEADER.split("\n")

        def line_of(fragment):
            return lines.index(fragment) + 1

        self.assertEqual(
            declarations_without_doc(SYNTHETIC_HEADER),
            [
                line_of("StrfenceStatus strfence_under_banner(void);"),
                line_of("StrfenceStatus strfence_under_plain(void);"),
                line_of("StrfenceStatus strfence_bare(void);"),
                line_of("StrfenceStatus strfence_shares_the_doc(void);"),
                # Its nearest line ends a comment that opened above the previous `;`: shared.
                line_of("StrfenceStatus strfence_after_trailing_block(void);"),
            ],
        )
        self.assertEqual(
            fields_without_doc(SYNTHETIC_HEADER),
            [
                line_of("    size_t bare_field;"),
                line_of("    size_t trailing_field; /** trailing comment, not accepted */"),
            ],
        )
        # A nearest-line-ends-with-*/ test would accept the banner and the plain block.
        banner = lines[line_of("StrfenceStatus strfence_under_banner(void);") - 2]
        self.assertTrue(banner.rstrip().endswith("*/") and not banner.lstrip().startswith("/**"))

    def test_every_len_and_max_parameter_states_its_unit(self):
        self.assertEqual(parameters_without_unit(self.HEADER), [])
        # The scan must keep seeing the length and budget parameters, or it would pass vacuously.
        lines = self.HEADER.split("\n")
        checked = [
            parameter
            for index, close in declaration_spans(lines)
            for parameter in parameter_names(" ".join(lines[index:close + 1]))
            if UNIT_PARAMETER_RE.search(parameter)
        ]
        self.assertGreaterEqual(len(checked), 141)
        self.assertIn("input_len", checked)
        self.assertIn("max_bytes", checked)
        self.assertIn("chunk_len", checked)
        self.assertIn("max_units", checked)

    def test_unit_guard_requires_a_unit_clause_after_the_parameter_name(self):
        lines = SYNTHETIC_HEADER.split("\n")

        def line_of(fragment):
            return next(number for number, line in enumerate(lines, start=1) if fragment in line)

        self.assertEqual(
            parameters_without_unit(SYNTHETIC_HEADER),
            [
                (line_of("StrfenceStatus strfence_unitless("), "input_len"),
                (line_of("StrfenceStatus strfence_unitless("), "max_bytes"),
                (line_of("StrfenceStatus strfence_cap_unitless("), "max_bytes"),
            ],
        )
        self.assertEqual(parameter_names("StrfenceStatus f(uint8_t *d, size_t d_len, void);"), ["d", "d_len"])
        self.assertEqual(parameter_names("size_t f(void);"), [])
        # Naming the parameter, or naming it before a verb without a unit, does not count.
        self.assertFalse(_states_unit("`max_bytes` is UTF-8 bytes and `input_len` is never given a unit", "input_len"))
        self.assertFalse(_states_unit("`max_bytes` floored to a scalar boundary", "max_bytes"))
        self.assertTrue(_states_unit("`input_len` and `max_bytes` are UTF-8 bytes", "max_bytes"))
        self.assertTrue(_states_unit("`*out_utf16_len` counts UTF-16 code units", "out_utf16_len"))
        self.assertTrue(_states_unit("`chunk_len` is the byte length of `chunk`", "chunk_len"))

    def test_every_name_in_a_comment_is_declared(self):
        self.assertEqual(undeclared_comment_names(self.HEADER), [])
        # The scan must keep seeing the comments, or it would pass vacuously.
        mentioned = {
            name for comment in COMMENT_RE.findall(self.HEADER) for name in HEADER_NAME_RE.findall(comment)
        }
        for name in ("strfence_stream_clamper_finish", "StrfenceStreamChunker", "STRFENCE_WRITER_STORAGE",
                     "strfence_*_sizeof", "strfence_<kind>_writer_init", "Strfence<Kind>Writer"):
            self.assertIn(name, mentioned)

    def test_comment_name_guard_rejects_undeclared_names_and_dead_wildcards(self):
        header = """\
/* Strfence bindings (`strfence.h`, `strfence::hygiene`, libstrfence_ffi.a): call
 * `strfence_json_writer_init` or any `strfence_<kind>_writer_init` on `Strfence<Kind>Writer`,
 * size it with `strfence_*_sizeof()`, and see STRFENCE_STATUS_OK. */
#define STRFENCE_STATUS_OK 0
/** Usage: `strfence_json_writer_t w;` or `StrfenceJsonWrite *w`. */
typedef struct StrfenceJsonWriter StrfenceJsonWriter;
/** Released by `strfence_*_deinit`; see
 *  STRFENCE_STATUS_OKAY. */
size_t strfence_json_writer_sizeof(void);
int strfence_json_writer_init(StrfenceJsonWriter *writer); /* not `strfence_json_writer_init_` */
"""
        self.assertEqual(
            undeclared_comment_names(header),
            [
                (5, "strfence_json_writer_t"),
                (5, "StrfenceJsonWrite"),
                (7, "strfence_*_deinit"),
                (8, "STRFENCE_STATUS_OKAY"),
                (10, "strfence_json_writer_init_"),
            ],
        )

    def test_storage_constants_are_documented_as_upper_bounds(self):
        for name, text in (("strfence.h", self.HEADER), ("bindings/c/README.md", self.README)):
            with self.subTest(document=name):
                flowing = flowing_text(text)
                self.assertNotRegex(flowing, r"(?i)\blower[ -]bounds?\b")
                self.assertRegex(flowing, r"`STRFENCE_\*_ALIGN` constants are upper bounds\b")
        # The wording this replaced was split over two comment lines.
        self.assertEqual(
            flowing_text(" *   borrowed. The constants are lower\n *   bounds that hold; `*_sizeof()`\n */"),
            "borrowed. The constants are lower bounds that hold; `*_sizeof()` */",
        )

    def test_header_and_readme_state_the_rules_a_caller_cannot_discover(self):
        for name, text in (("strfence.h", self.HEADER), ("bindings/c/README.md", self.README)):
            flowing = flowing_text(text).replace("`", "")
            for rule in (
                "must not let a C++ exception escape and must not longjmp out",
                "an exception that reaches the library is undefined behaviour",
                "must serialise all calls on one handle, including those taking a const pointer",
                "max_bytes == 0 returns STRFENCE_STATUS_ZERO_LIMIT without validating input",
                "writer needs no release after its *_",
                "finished writer must not be used again before a new *_",
            ):
                with self.subTest(document=name, rule=rule):
                    self.assertTrue(rule.lower() in flowing.lower(), f"{name} does not state: {rule}")

    def test_readme_snippet_uses_everything_it_declares(self):
        blocks = re.findall(r"^```c\n(.*?)^```$", self.README, re.MULTILINE | re.DOTALL)
        self.assertEqual(len(blocks), 1)
        declared, uses = c_block_names(blocks[0])
        self.assertGreaterEqual(len(declared), 9)
        # An unused variable fails the -Wall -Wextra -Werror build the smoke test enforces.
        self.assertEqual([name for name in declared if uses[name] < 2], [])
        exports = set(re.findall(r"\bstrfence_\w+(?=\s*\()", COMMENT_RE.sub(" ", self.HEADER)))
        self.assertEqual({name for name in uses if name.startswith("strfence_")} - exports, set())
        self.assertEqual(
            c_block_names("StrfenceUtf8Error err; /* err */\nuint8_t out[4];\nf(out);\n"),
            (["err", "out"], collections.Counter(StrfenceUtf8Error=1, err=1, uint8_t=1, out=2, f=1)),
        )


class SmokeDriverMainTests(unittest.TestCase):
    """`main()` end to end with the toolchain mocked: the builders alone do not prove that the
    standards matrix is linked and run."""

    def run_main(self, outcomes=None, which=lambda name: f"/usr/bin/{name}", argv=("--skip-build", "--cxx", "clang++")):
        """Run `c_smoke.main` against a fake repository and record every `subprocess.run` call.

        `outcomes` maps a call index to the `(returncode, stdout)` that call returns; every
        other call succeeds and prints `EXPECTED_OUTPUT`. `which` answers `shutil.which`. The
        POSIX branch runs on every OS because `main` reads nothing but `os.name`. Returns
        `(status, calls, output, repo)` with `calls` as `(command, kwargs)` pairs.
        """
        outcomes = outcomes or {}
        calls = []

        def record(command, **kwargs):
            calls.append((list(command), kwargs))
            returncode, stdout = outcomes.get(len(calls) - 1, (0, c_smoke.EXPECTED_OUTPUT + "\n"))
            return mock.Mock(returncode=returncode, stdout=stdout, stderr="")

        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            library = repo / c_smoke.static_library()
            library.parent.mkdir(parents=True)
            library.write_bytes(b"")
            output = io.StringIO()
            with (
                mock.patch.object(c_smoke, "REPO", repo),
                mock.patch.object(c_smoke, "os", types.SimpleNamespace(name="posix")),
                mock.patch.object(c_smoke.shutil, "which", side_effect=which),
                mock.patch.object(c_smoke.subprocess, "run", side_effect=record),
                contextlib.redirect_stdout(output),
                contextlib.redirect_stderr(output),
            ):
                status = c_smoke.main(list(argv))
        return status, calls, output.getvalue(), repo

    def test_main_links_and_runs_the_default_build_plus_every_standard(self):
        status, calls, output, repo = self.run_main()
        self.assertEqual(status, 0, output)
        self.assertEqual(len(calls), 10, "five builds, each immediately followed by its run")
        self.assertEqual(output.count(c_smoke.EXPECTED_OUTPUT), 5)
        compiles = [command for command, kwargs in calls if not kwargs.get("capture_output")]
        runs = [(command, kwargs) for command, kwargs in calls if kwargs.get("capture_output")]
        self.assertEqual(len(compiles), 5)
        self.assertEqual(len(runs), 5)
        executable = Path(runs[0][0][0])
        self.assertEqual(executable.name, c_smoke.smoke_executable("c_smoke").name)
        self.assertEqual(runs[0][0], [str(executable)])
        self.assertEqual(runs[0][1]["cwd"], executable.parent)
        library = repo / c_smoke.static_library()
        self.assertEqual(
            compiles[0],
            c_smoke.posix_command(
                repo / c_smoke.SMOKE_SOURCE, library, repo / c_smoke.HEADER_DIR, executable,
                compiler="cc", extra_flags=[],
            ),
        )
        self.assertEqual([command[0] for command in compiles], ["cc", "cc", "cc", "clang++", "clang++"])
        self.assertEqual(
            [command[1] for command in compiles], ["-std=c11", "-std=c99", "-std=c17", "-std=c++17", "-std=c++20"]
        )
        for index, (language, standard) in enumerate(c_smoke.STANDARDS, start=1):
            target = c_smoke.standard_executable(executable, standard)
            self.assertEqual(target.name, c_smoke.smoke_executable(f"c_smoke_{standard}").name)
            self.assertEqual(
                compiles[index],
                c_smoke.standard_command(
                    repo / c_smoke.SMOKE_SOURCE, library, repo / c_smoke.HEADER_DIR, target,
                    language, standard, compiler="cc", cxx_compiler="clang++", extra_flags=[],
                ),
            )
            self.assertEqual(runs[index][0], [str(target)])
            self.assertEqual(runs[index][1]["cwd"], executable.parent)
        # Each compile hands its own executable to the linker and that binary is what runs next.
        targets = [command[-1] for command in compiles]
        self.assertEqual(len(set(targets)), 5)
        for index, target in enumerate(targets):
            self.assertTrue(target.startswith("-o"))
            self.assertEqual(target[2:], runs[index][0][0])
            self.assertIs(calls[2 * index][0], compiles[index])
            self.assertIs(calls[2 * index + 1][0], runs[index][0])

    def test_main_fails_when_a_standard_build_or_run_fails(self):
        # The third compile (the first STANDARDS build) fails: nothing runs after it.
        status, calls, _, _ = self.run_main(outcomes={4: (2, "")})
        self.assertEqual(status, 2)
        self.assertEqual(len(calls), 5)
        # A standard binary that exits 0 without the pass line counts as a failure.
        status, calls, output, _ = self.run_main(outcomes={7: (0, "")})
        self.assertEqual(status, 1)
        self.assertEqual(len(calls), 8)
        self.assertIn("without reporting", output)
        # A standard binary that crashes is reported with its own exit status.
        status, calls, output, _ = self.run_main(outcomes={3: (3, c_smoke.EXPECTED_OUTPUT + "\n")})
        self.assertEqual(status, 3)
        self.assertEqual(len(calls), 4)

    def test_main_rejects_a_missing_cxx_compiler(self):
        status, calls, output, _ = self.run_main(which=lambda name: None if name == "clang++" else f"/usr/bin/{name}")
        self.assertEqual(status, 1)
        self.assertEqual(calls, [], "no build may start before both compilers are found")
        self.assertIn("clang++ not found on PATH", output)
        # The --compiler behaviour is unchanged.
        status, calls, output, _ = self.run_main(which=lambda name: None if name == "cc" else f"/usr/bin/{name}")
        self.assertEqual(status, 1)
        self.assertEqual(calls, [])
        self.assertIn("cc not found on PATH", output)


def _ci_step(workflow, name):
    return workflow.split(f"      - name: {name}\n")[1].split("      - name:")[0]


class CIWiringTests(unittest.TestCase):
    def setUp(self):
        self.workflow = (REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8")

    def test_ci_runs_the_c_smoke_on_every_platform_through_the_driver(self):
        step = _ci_step(self.workflow, "Test C99/C11 FFI bindings (debug, release, and C smoke)")
        self.assertIn("-EB dev/c_smoke.py --toolchain '${{ matrix.rust }}'", step)
        self.assertIn('if [[ "$RUNNER_OS" == Windows ]]; then\n            py=python\n          fi', step)
        self.assertNotIn('RUNNER_OS" != Windows', step, "the C smoke must no longer be skipped on Windows")
        self.assertIn("cargo +${{ matrix.rust }} test --offline --manifest-path bindings/c/Cargo.toml", step)
        self.assertIn("cargo +${{ matrix.rust }} test --release --offline --manifest-path bindings/c/Cargo.toml", step)

    def test_ci_installs_the_c_bindings_and_consumes_them_on_every_platform(self):
        step = _ci_step(self.workflow, "Install the C bindings and consume them through pkg-config and CMake")
        self.assertIn(
            "-EB dev/install_c_bindings.py --prefix \"$RUNNER_TEMP/strfence-install\" "
            "--toolchain '${{ matrix.rust }}' --skip-build --verify $requirements",
            step,
        )
        self.assertIn("requirements=--require-cmake", step)
        self.assertIn(
            'if [[ "$RUNNER_OS" == Linux ]]; then\n            requirements="$requirements --require-pkg-config"',
            step,
        )
        self.assertNotIn("RUNNER_OS\" != Windows", step)
        # The consumer step needs the release static library the smoke step builds.
        smoke = self.workflow.index("- name: Test C99/C11 FFI bindings (debug, release, and C smoke)\n")
        install = self.workflow.index("- name: Install the C bindings and consume them through pkg-config and CMake\n")
        self.assertLess(smoke, install)

    def test_ci_keeps_end_of_life_python_39_on_the_last_setup_python_v6(self):
        job = self.workflow.split("\n  bindings-python:\n")[1].split("\n  sanitizers:\n")[0]
        # No CPython 3.9 build exists for the newest Ubuntu image, so 3.9 pins Ubuntu 24.04.
        self.assertIn('- os: ubuntu-24.04\n            python: "3.9"\n', job)
        self.assertNotIn('os: [ubuntu-latest]\n        python: ["3.9",', job)
        # Two conditional steps instead of an expression inside `uses:`, which GitHub rejects.
        self.assertIn("- uses: actions/setup-python@ece7cb06caefa5fff74198d8649806c4678c61a1 # v6.3.0\n        if: matrix.python == '3.9'\n", job)
        self.assertIn("- uses: actions/setup-python@6d4fd22b20465ccc0f7354476588e8df7c9ca0e0 # v7.1.0\n        if: matrix.python != '3.9'\n", job)
        self.assertNotIn("@${{", job, "expressions inside `uses` break workflow parsing")

    def test_ci_sanitizer_job_is_pinned_and_covers_miri_asan_and_ubsan(self):
        job = self.workflow.split("\n  sanitizers:\n")[1]
        self.assertIn("rustup toolchain install nightly-2026-12-30 --profile minimal --component miri --component rust-src", job)
        self.assertIn("cargo +nightly-2026-12-30 miri test --offline --manifest-path bindings/c/Cargo.toml", job)
        self.assertIn('RUSTFLAGS="-Zsanitizer=address" cargo +nightly-2026-12-30 test --offline --manifest-path bindings/c/Cargo.toml --target x86_64-unknown-linux-gnu', job)
        self.assertIn('--compiler clang --extra-flags "-fsanitize=undefined,float-divide-by-zero -fno-sanitize-recover=all"', job)
        # The C++ modes of the standards matrix link the clang UBSan runtime through clang++.
        self.assertIn(
            '--extra-flags "-fsanitize=undefined,float-divide-by-zero -fno-sanitize-recover=all" '
            "--skip-build --cxx clang++",
            job,
        )
        self.assertNotRegex(job, r"\+nightly(?!-)", "every nightly toolchain use must be pinned to a date")

    def test_docs_state_the_standards_matrix(self):
        for document in ("bindings/c/README.md", "docs/architecture.md", "dev/README.md", "CONTRIBUTING.md"):
            text = (REPO / document).read_text(encoding="utf-8")
            with self.subTest(document=document):
                for standard in ("C99", "C11", "C17", "C++17", "C++20"):
                    self.assertIn(standard, text, f"{document} does not state the {standard} mode")
        self.assertIn("--cxx clang++", (REPO / "CONTRIBUTING.md").read_text(encoding="utf-8"))

    def test_c_readme_states_the_ci_matrix_and_what_verify_needs(self):
        job = self.workflow.split("\n  test:\n")[1].split("\n    steps:\n")[0]
        self.assertIn(
            "        os: [ubuntu-latest, macos-latest, windows-latest]\n        rust: [stable]\n"
            '        include:\n          - os: ubuntu-latest\n            rust: "1.85.0"',
            job,
        )
        readme = flowing_text((REPO / "bindings/c/README.md").read_text(encoding="utf-8"))
        self.assertIn("runs on Linux with Rust 1.85.0 and stable, and on macOS and Windows with stable.", readme)
        self.assertIn("(CMake on every OS, `pkg-config` required on Linux)", readme)
        self.assertNotIn("both supported toolchains", readme)
        self.assertIn("through each of `pkg-config` and CMake that is on `PATH`, and fails when neither is", readme)

    def test_contributing_documents_the_driver_and_installer(self):
        guide = (REPO / "CONTRIBUTING.md").read_text(encoding="utf-8")
        for command in ("python3 -EB dev/c_smoke.py", "python3 -EB dev/install_c_bindings.py"):
            self.assertTrue(command in guide, f"CONTRIBUTING.md does not mention {command}")
        self.assertNotIn("EXT_SUFFIX", guide, "stage the wheel instead of the shared library")


if __name__ == "__main__":
    unittest.main()
