"""Compare the C header's structs, enum and prototypes with the Rust definitions they mirror."""

from pathlib import Path
import re
import unittest


REPO = Path(__file__).resolve().parent.parent
HEADER = REPO / "bindings/c/include/strfence.h"
LIBRARY = REPO / "bindings/c/src/lib.rs"

C_TYPES = {
    "usize": "size_t", "u8": "uint8_t", "u32": "uint32_t", "u64": "uint64_t",
    "i32": "int32_t", "bool": "bool", "c_char": "char", "c_void": "void",
    "Option<StrfenceChunkCallback>": "StrfenceChunkCallback",
}
# Without `no_mangle` a function is missing from the library's symbols, so C cannot link it.
EXPORT = r'#\[unsafe\(no_mangle\)\]\s*pub (?:unsafe )?extern "C" fn '


def split_arguments(text):
    """Split on commas that are outside brackets, dropping empty items."""
    items, depth, current = [], 0, ""
    for previous, char in zip(" " + text, text):
        if char in "(<[":
            depth += 1
        elif char in ")]" or (char == ">" and previous != "-"):
            depth -= 1
        if char == "," and depth == 0:
            items.append(current)
            current = ""
        else:
            current += char
    return [item.strip() for item in [*items, current] if item.strip()]


def strip_c_comments(text):
    return re.sub(r"/\*.*?\*/", " ", text, flags=re.S)


def strip_rust_comments(text):
    return re.sub(r"//[^\n]*", "", text)


def c_declaration(text):
    """Split `const uint8_t *input` into its type without spaces at `*`, and its name."""
    kind, name = re.fullmatch(r"(.*?)(\w+)", text.strip(), re.S).groups()
    return re.sub(r"\s*\*\s*", "*", " ".join(kind.split())), name


def c_type(rust):
    """Spell a Rust FFI type the way the header does."""
    rust = " ".join(rust.split())
    pointer = re.fullmatch(r"\*(const|mut) (.*)", rust)
    if pointer:
        return ("const " if pointer[1] == "const" else "") + c_type(pointer[2]) + "*"
    rust = re.sub(r"(?:\w+::)+", "", rust)
    return C_TYPES.get(rust, rust)


def header_abi(text):
    text = strip_c_comments(text)
    structs = {
        name: [c_declaration(field) for field in body.split(";") if field.strip()]
        for name, body in re.findall(r"typedef struct (\w+) \{(.*?)\}", text, re.S)
    }
    enums = {
        name: dict(re.findall(r"(\w+)\s*=\s*(\d+)", body))
        for name, body in re.findall(r"typedef enum (\w+) \{(.*?)\}", text, re.S)
    }
    functions = {}
    for result, name, body in re.findall(
            r"^((?:const )?\w+[ *]+)(strfence_\w+)\s*\(([^()]*)\)\s*;", text, re.M):
        arguments = [] if body.strip() in ("", "void") else split_arguments(body)
        returned, _ = c_declaration(result + "result")
        functions[name] = (returned, [c_declaration(argument) for argument in arguments])
    return structs, enums, functions


def expand_macros(text):
    """Substitute each `macro_rules!` invocation that exports functions into its body."""
    expanded = []
    for name, pattern, body in re.findall(
            r"macro_rules! (\w+) \{\s*\((.*?)\n\s*\) => \{(.*?)\n    \};\n\}", text, re.S):
        if 'extern "C" fn' not in body:
            continue
        parameters = [re.search(r"\$(\w+):\w+$", item)[1] for item in split_arguments(pattern)]
        for call in re.findall(rf"^{name}!\((.*?)^\);", text, re.S | re.M):
            values = [re.sub(r"^\w+:\s+", "", item) for item in split_arguments(call)]
            if len(values) != len(parameters):
                raise ValueError(f"{name}! takes {len(parameters)} arguments, got {len(values)}")
            bindings = dict(zip(parameters, values))
            expanded.append(re.sub(r"\$(\w+)", lambda match: bindings.get(match[1], match[0]), body))
    return re.sub(r"macro_rules! \w+ \{.*?\n\}", "", text, flags=re.S) + "\n".join(expanded)


def rust_abi(text):
    text = expand_macros(strip_rust_comments(text.partition("\n#[cfg(test)]\nmod ")[0]))
    attributes = r"#\[repr\(C\)\]\s*(?:#\[[^\]]*\]\s*)*"
    structs = {}
    for name, body in re.findall(attributes + r"pub struct (\w+) \{(.*?)\n\}", text, re.S):
        fields = [re.sub(r"^pub(?:\(\w+\))? ", "", field) for field in split_arguments(body)]
        structs[name] = [
            (c_type(kind), field.strip())
            for field, _, kind in (field.partition(":") for field in fields)
        ]
    enums = {}
    for name, body in re.findall(attributes + r"pub enum (\w+) \{(.*?)\n\}", text, re.S):
        enums[name] = {
            f"{name}_{variant}".replace("_", "").upper(): value
            for variant, value in re.findall(r"(\w+)\s*=\s*(\d+)", body)
        }
    functions = {}
    for name, body, result in re.findall(
            EXPORT + r'(strfence_\w+)\s*\((.*?)\)\s*(?:->\s*([^{]+?)\s*)?\{', text, re.S):
        arguments = [argument.partition(":") for argument in split_arguments(body)]
        functions[name] = (
            c_type(result) if result else "void",
            [(c_type(kind), argument.strip()) for argument, _, kind in arguments],
        )
    return structs, enums, functions


def differences(header, library):
    """Describe every way the header disagrees with the library."""
    found = []
    (structs, enums, functions), (rust_structs, rust_enums, rust_functions) = header, library
    for kind, ours, theirs in (("struct", structs, rust_structs), ("function", functions, rust_functions)):
        for name in sorted(ours.keys() | theirs.keys()):
            if name not in theirs:
                found.append(f"{kind} {name} is declared but not defined")
            elif name not in ours:
                found.append(f"{kind} {name} is defined but not declared")
            elif ours[name] != theirs[name]:
                found.append(f"{kind} {name} differs: {ours[name]} != {theirs[name]}")
    for name, values in enums.items():
        plain = {variant.replace("_", "").upper(): value for variant, value in values.items()}
        if plain != rust_enums.get(name):
            found.append(f"enum {name} differs")
    return found


class HeaderAbiTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.header = HEADER.read_text(encoding="utf-8")
        cls.library = LIBRARY.read_text(encoding="utf-8")
        cls.rust = rust_abi(cls.library)

    def test_header_matches_the_library(self):
        structs, enums, functions = header_abi(self.header)
        # Guards against a parser that silently stops matching and compares nothing.
        self.assertGreaterEqual(len(structs), 25)
        self.assertGreaterEqual(len(functions), 149)
        self.assertEqual(list(enums), ["StrfenceStatus"])
        prototypes = re.findall(r"\b(strfence_\w+)\s*\([^()]*\)\s*;", strip_c_comments(self.header))
        self.assertEqual(sorted(functions), sorted(prototypes))
        exported = self.library.partition("\n#[cfg(test)]\nmod ")[0]
        plain = re.findall(EXPORT + r"(strfence_\w+)", strip_rust_comments(exported))
        self.assertLessEqual(set(plain), set(self.rust[2]))
        self.assertEqual(differences(header_abi(self.header), self.rust), [])

    def assert_reported(self, old, new, *expected):
        self.assertEqual(self.header.count(old), 1, old)
        changed = differences(header_abi(self.header.replace(old, new)), self.rust)
        self.assertEqual([item.split(" differs")[0] for item in changed], list(expected))

    def test_swapped_struct_fields_are_reported(self):
        body = re.search(r"typedef struct StrfenceXmlClampResult \{.*?\}", self.header, re.S)[0]
        swapped = (body.replace(" escaped_len;", " @;").replace(" original_len;", " escaped_len;")
                   .replace(" @;", " original_len;"))
        self.assertNotEqual(body, swapped)
        self.assert_reported(body, swapped, "struct StrfenceXmlClampResult")

    def test_swapped_and_retyped_parameters_are_reported(self):
        prototype = re.search(
            r"strfence_utf16_clamp_for_suffix\([^()]*\);", self.header)[0]
        swapped = (prototype.replace("max_units", "@").replace("suffix_units", "max_units")
                   .replace("@", "suffix_units"))
        self.assert_reported(prototype, swapped, "function strfence_utf16_clamp_for_suffix")
        self.assert_reported(prototype, prototype.replace("size_t max_units", "uint32_t max_units"),
                             "function strfence_utf16_clamp_for_suffix")

    def test_missing_functions_and_changed_status_codes_are_reported(self):
        prototype = re.search(r"const char \*strfence_version\(void\);", self.header)[0]
        self.assert_reported(
            prototype, prototype + "\nvoid strfence_does_not_exist(void);",
            "function strfence_does_not_exist is declared but not defined")
        self.assert_reported(prototype, "", "function strfence_version is defined but not declared")
        code = re.search(r"STRFENCE_STATUS_NULL_POINTER = \d+", self.header)[0]
        self.assert_reported(code, "STRFENCE_STATUS_NULL_POINTER = 77", "enum StrfenceStatus")

    def test_a_function_that_is_not_exported_is_reported(self):
        export = '#[unsafe(no_mangle)]\npub unsafe extern "C" fn strfence_xml_escaped_len('
        self.assertEqual(self.library.count(export), 1)
        hidden = self.library.replace(export, export.partition("\n")[2])
        self.assertEqual(differences(header_abi(self.header), rust_abi(hidden)),
                         ["function strfence_xml_escaped_len is declared but not defined"])


if __name__ == "__main__":
    unittest.main()
