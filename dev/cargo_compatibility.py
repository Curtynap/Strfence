"""Extract an attributed Rust minimum from Cargo metadata or an explicit README declaration.

The caller binds the bytes to the package, workspace root and README used by the
build. This helper performs no I/O. A missing text leaves the ordinary log in use.
"""
from dataclasses import dataclass
import re
import sys
from typing import Optional

MIN_TOML_PYTHON = (3, 11)

try:
    import tomllib
except ImportError:  # The ordinary reviewer also runs on Python before 3.11.
    tomllib = None


def parser_unavailable_message(version_info=None, executable=None):
    """Describe why TOML manifest parsing is unavailable and how to fix it."""
    info = sys.version_info if version_info is None else version_info
    detected = ".".join(str(part) for part in info[:3])
    interp = sys.executable if executable is None else executable
    required = ".".join(str(part) for part in MIN_TOML_PYTHON)
    if tuple(info[:2]) < MIN_TOML_PYTHON:
        detail = f"detected Python {detected} at {interp}"
    else:
        detail = f"Python {detected} at {interp} lacks stdlib 'tomllib'"
    return (
        f"Cargo manifest compatibility parsing requires Python {required}+ with stdlib 'tomllib' ({detail}). "
        f"Re-run with Python {required} or newer."
    )


def require_toml_parser():
    """Return stdlib tomllib or raise an actionable RuntimeError when unavailable."""
    if tomllib is None:
        raise RuntimeError(parser_unavailable_message())
    return tomllib


@dataclass(frozen=True)
class CompatibilityEvidence:
    status: str
    text: Optional[str] = None


# Cargo accepts one, two or three components without operators or prereleases.
NUMBER = r"(?:0|[1-9][0-9]{0,19})"
VERSION = rf"{NUMBER}(?:\.{NUMBER}){{0,2}}"
HEADING = re.compile(r"^ {0,3}(#{1,6})[ \t]+(.+?)[ \t]*#*[ \t]*$")
TITLES = {"minimum supported rust version", "minimum supported rust version (msrv)",
          "rust version support", "msrv"}
CLAIM = re.compile(
    rf"(?:currently, this crate supports all rust versions starting at rust |"
    rf"(?:the |our |this crate's )?minimum supported rust version(?: \(msrv\))? is (?:rust )?|"
    rf"msrv[ \t]*:[ \t]*(?:rust )?)(?P<version>{VERSION})\.?",
    re.IGNORECASE | re.ASCII,
)
# These sentences describe future policy changes, independent of the stated current floor.
# Match the complete paragraph so a feature exception cannot disappear in a summary.
CHANGE_POLICY = re.compile(
    r"(?:Bumping|Raising) the (?:Minimum Supported Rust Version \(MSRV\)|MSRV) "
    r"is (?:\*not\* |not )?considered a breaking change"
    r"(?:, but will not be done without good reasons)?\."
    r"(?: The latest [1-9][0-9]? stable Rust versions will always be supported(?: no matter what)?\.)?",
    re.ASCII,
)
# A direct whole-crate declaration elsewhere in the README can veto a conflicting
# manifest. Finding this text alone never supplies an actionable minimum.
EXPLICIT_FLOOR = re.compile(
    rf"^ *This crate's minimum supported (?:`rustc`|rustc|Rust)\s+version\s+is\s+"
    rf"(?:`(?P<quoted>{VERSION})`|(?P<plain>{VERSION}))\.(?=\s|$)",
    re.IGNORECASE | re.MULTILINE | re.ASCII,
)
MAX_DOCUMENT_BYTES = 256 * 1024


def _components(value):
    if not isinstance(value, str) or not re.fullmatch(VERSION, value):
        return None
    parts = [int(n) for n in value.split(".")]
    if any(n > (1 << 64) - 1 for n in parts):
        return None
    return tuple(parts + [0] * (3 - len(parts)))


def _table(data):
    if tomllib is None or not isinstance(data, bytes) or len(data) > MAX_DOCUMENT_BYTES:
        return None
    try:
        return tomllib.loads(data.decode("utf-8"))
    except (ValueError, RecursionError):
        return None


def _readme_claim(data, package_name, manifest_version):
    """Recognize one complete plain-text declaration under a top-level ATX heading."""
    if data is None:
        return "missing", None, None
    if not isinstance(data, bytes) or len(data) > MAX_DOCUMENT_BYTES:
        return "unknown", None, None
    try:
        document = data.decode("utf-8")
    except UnicodeDecodeError:
        return "unknown", None, None

    manifest_floor = _components(manifest_version)
    other_floors = set()
    for match in EXPLICIT_FLOOR.finditer(document):
        value = _components(match["quoted"] or match["plain"])
        if value is None:
            return "unknown", None, None
        other_floors.add(value)
        if len(other_floors) > 1 or (manifest_floor is not None and manifest_floor != value):
            return "conflict", None, None
    lines = document.split("\n")
    sections = []
    depth = 0
    fence = ""
    opaque_html = False
    root_title = None
    explicit_scope_required = False
    for number, raw in enumerate(lines, 1):
        line = raw.removesuffix("\r")
        stripped = line.lstrip(" ")
        if fence:
            if depth:
                return "unknown", None, None
            if re.fullmatch(re.escape(fence[0]) + "{%d,}[ \t]*" % len(fence), stripped) and len(line) - len(stripped) <= 3:
                fence = ""
            continue
        marker = re.match(r"^ {0,3}(`{3,}|~{3,})", line)
        if marker:
            if depth:
                return "unknown", None, None
            fence = marker.group(1)
            continue
        # Raw HTML can enclose examples or hide headings, even across blank lines.
        # Treat following headings as ambiguous instead of interpreting Markdown as HTML.
        if stripped.startswith("<") or "<!--" in line:
            opaque_html = True
        heading = HEADING.fullmatch(line)
        if heading:
            level = len(heading.group(1))
            if depth and level > depth:
                return "unknown", None, None
            depth = 0
            title = heading.group(2).casefold()
            if title in TITLES:
                if opaque_html or sections or level > 2:
                    return "unknown", None, None
                explicit_scope_required = level == 2 and root_title not in (None, package_name.casefold())
                depth = level
                sections.append([])
            if level == 1:
                root_title = title
        elif depth and line.strip():
            if not line.isascii() or line[0].isspace() or any(ord(c) < 32 for c in line):
                return "unknown", None, None
            sections[-1].append((number, line))
    if not sections:
        return ("unknown" if other_floors and manifest_floor is None else "missing"), None, None
    body = sections[0]
    paragraphs = []
    previous = 0
    for number, line in body:
        if number != previous + 1 or not paragraphs:
            paragraphs.append([])
        paragraphs[-1].append(line.strip())
        previous = number
    if not paragraphs or any(not CHANGE_POLICY.fullmatch(" ".join(p)) for p in paragraphs[1:]):
        return "unknown", None, None
    statement = " ".join(paragraphs[0])
    if explicit_scope_required and not statement.casefold().startswith("currently, this crate supports all rust versions "):
        return "unknown", None, None
    match = CLAIM.fullmatch(statement)
    if not match or _components(match["version"]) is None:
        return "unknown", None, None
    if other_floors and _components(match["version"]) not in other_floors:
        return "conflict", None, None
    return "readme", match["version"], body[0][0]


def compatibility_evidence(manifest, *, workspace_manifest=None, readme=None):
    """Return evidence for a caller-bound package. Unknown or conflicting claims abstain."""
    if tomllib is None:
        return CompatibilityEvidence("parser-unavailable")
    root = _table(manifest)
    package = root.get("package") if root is not None else None
    if not isinstance(package, dict) or not isinstance(package.get("name"), str) or not package["name"]:
        return CompatibilityEvidence("invalid-manifest")
    version = package.get("rust-version")
    origin = "Cargo.toml [package]"
    if isinstance(version, dict):
        if set(version) != {"workspace"} or version["workspace"] is not True:
            return CompatibilityEvidence("invalid-manifest")
        # A package can itself be the Cargo workspace root.
        parent = root if "workspace" in root else _table(workspace_manifest)
        workspace = parent.get("workspace") if parent is not None else None
        inherited = workspace.get("package") if isinstance(workspace, dict) else None
        if not isinstance(inherited, dict) or "rust-version" not in inherited:
            return CompatibilityEvidence("missing-workspace-version")
        version = inherited["rust-version"]
        origin = "Workspace Cargo.toml [workspace.package]"
    if version is not None and _components(version) is None:
        return CompatibilityEvidence("invalid-manifest")

    active_readme = None if package.get("readme") is False else readme
    status, documented, line = _readme_claim(active_readme, package["name"], version)
    if status == "conflict":
        return CompatibilityEvidence("conflict")
    if status == "unknown":
        return CompatibilityEvidence("unresolved-readme")
    if version is not None and documented and _components(version) != _components(documented):
        return CompatibilityEvidence("conflict")
    if version is not None:
        return CompatibilityEvidence("manifest" if origin.startswith("Cargo.toml") else "workspace",
                                     f'{origin} declares rust-version = "{version}".')
    if documented:
        return CompatibilityEvidence("readme", f"Package README line {line} declares a minimum Rust version of {documented}.")
    return CompatibilityEvidence("missing")
