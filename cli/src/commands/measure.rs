use strfence::csv::csv_field_len;
use strfence::json::json_escaped_len;
use strfence::url::percent_encoded_len;
use strfence::utf16::utf16_len;
use strfence::xml::xml_escaped_len;

use crate::{Args, Command, Example, Failure, Field, FieldKind, Output, Spec};

pub struct Measure;

const fn count(name: &'static str, help: &'static str) -> Field {
    Field {
        name,
        help,
        kind: FieldKind::Count,
        optional: false,
    }
}

static SPEC: Spec = Spec {
    name: "measure",
    summary: "Measure text in every unit that a size limit might use.",
    description: "Measure text in bytes, characters, UTF-16 units and lines, and its size once \
        escaped for JSON, CSV, URLs and XML. Use it to check whether text fits a limit before \
        sending or storing it.",
    args: &[],
    list: None,
    fields: &[
        count("bytes", "Size in UTF-8 bytes."),
        count("chars", "Number of Unicode characters (scalar values)."),
        count(
            "utf16",
            "Length in UTF-16 units, as in JavaScript, Java and Windows.",
        ),
        count("lines", "Number of lines. LF, CRLF and CR each end one."),
        count(
            "json_bytes",
            "Bytes once escaped for JSON, without the quotes around it.",
        ),
        count(
            "csv_bytes",
            "Bytes as a CSV field, with quotes if it needs them.",
        ),
        count("url_bytes", "Bytes once percent-encoded for a URL."),
        count("xml_bytes", "Bytes once escaped for XML or HTML."),
    ],
    prints: None,
    examples: &[Example {
        text: "<é 🦀>\n",
        args: &[],
        result: r#"{"bytes":10,"chars":6,"utf16":7,"lines":1,"json_bytes":11,"csv_bytes":12,"url_bytes":30,"xml_bytes":16}"#,
    }],
};

impl Command for Measure {
    fn spec(&self) -> &'static Spec {
        &SPEC
    }

    fn run(&self, text: &str, _: &Args, out: &mut Output) -> Result<(), Failure> {
        let unfinished = !text.is_empty() && !text.ends_with(['\n', '\r']);
        out.finish(&[
            ("bytes", text.len().into()),
            ("chars", text.chars().count().into()),
            ("utf16", utf16_len(text).into()),
            ("lines", (line_ends(text) + u64::from(unfinished)).into()),
            ("json_bytes", json_escaped_len(text).into()),
            ("csv_bytes", csv_field_len(text).into()),
            ("url_bytes", percent_encoded_len(text).into()),
            ("xml_bytes", xml_escaped_len(text).into()),
        ])
    }
}

/// Counts line ends. LF, CRLF and a bare CR each count once.
pub fn line_ends(text: &str) -> u64 {
    let count = |end| text.bytes().filter(|&b| b == end).count();
    let (feeds, bare) = (count(b'\n'), count(b'\r'));
    let pairs = if bare == 0 {
        0
    } else {
        text.matches("\r\n").count()
    };
    (feeds + bare - pairs) as u64
}
