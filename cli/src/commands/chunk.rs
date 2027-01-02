use std::fmt::Write as _;

use strfence::markdown::{MarkdownChunkError, chunk_str_markdown};
use strfence::{ChunkError, chunk_str};

use super::{size, without_mark};
use crate::{
    Arg, ArgKind, Args, Command, Example, Failure, Field, FieldKind, List, MAX_COUNT, Need, Output,
    Spec,
};

pub struct Chunk;

static SPEC: Spec = Spec {
    name: "chunk",
    summary: "Split text into pieces that each fit a byte limit, losing nothing.",
    description: "Split text into pieces that each fit max_bytes, for example to send a long \
        text as several messages or to index it. No character is cut in half. A flag, a \
        joined emoji or a letter with a separate accent is several characters, so it can be \
        cut between them. Without markdown, joining the pieces gives back the exact text. \
        With markdown, pieces end at block, line or word breaks if possible, and a web \
        address is cut only if it is longer than a piece. A code block that has to be split \
        is closed in one piece and reopened in the next. A piece can be blank, so skip it \
        when you send messages.",
    args: &[
        Arg {
            name: "max_bytes",
            help: "Largest size of a piece in UTF-8 bytes.",
            kind: ArgKind::Count {
                min: 1,
                max: MAX_COUNT,
            },
            need: Need::Required,
        },
        Arg {
            name: "markdown",
            help: "Treat the text as Markdown and keep code blocks intact. Leaves out a byte order \
                mark at the start.",
            kind: ArgKind::Flag,
            need: Need::Optional,
        },
    ],
    list: Some(List {
        name: "chunks",
        help: "The pieces, in order.",
        fields: &[Field {
            name: "text",
            help: "One piece. It can be blank.",
            kind: FieldKind::Text,
            optional: false,
        }],
    }),
    fields: &[Field {
        name: "count",
        help: "Number of pieces.",
        kind: FieldKind::Count,
        optional: false,
    }],
    prints: Some("text"),
    examples: &[
        Example {
            text: "café!",
            args: &[("max_bytes", "4")],
            result: r#"{"chunks":[{"text":"caf"},{"text":"é!"}],"count":2}"#,
        },
        Example {
            text: "```sh\nmake\nmake test\n```\n",
            args: &[("max_bytes", "20"), ("markdown", "true")],
            result: r#"{"chunks":[{"text":"```sh\nmake\n```"},{"text":"```sh\nmake test\n```\n"}],"count":2}"#,
        },
    ],
};

impl Command for Chunk {
    fn spec(&self) -> &'static Spec {
        &SPEC
    }

    fn run(&self, text: &str, args: &Args, out: &mut Output) -> Result<(), Failure> {
        let max = size(args.need_count("max_bytes")?);
        let mut count = 0_u64;
        if args.flag("markdown")? {
            let mut rendered = String::new();
            for chunk in chunk_str_markdown(without_mark(text), max)
                .map_err(|error| markdown_error(&error))?
            {
                rendered.clear();
                // Writing to a `String` does not fail.
                let _ = write!(rendered, "{chunk}");
                out.item(&[("text", rendered.as_str().into())])?;
                count += 1;
            }
        } else {
            for chunk in chunk_str(text, max).map_err(|error| chunk_error(&error))? {
                out.item(&[("text", chunk.into())])?;
                count += 1;
            }
        }
        out.finish(&[("count", count.into())])
    }
}

fn too_small(required: usize, offset: usize) -> Failure {
    Failure::usage(format!(
        "max_bytes is too small: the text at byte {offset} needs at least {required}"
    ))
}

fn chunk_error(error: &ChunkError) -> Failure {
    match *error {
        ChunkError::CharacterTooWide {
            offset, required, ..
        } => too_small(required, offset),
        _ => Failure::usage(error.to_string()),
    }
}

fn markdown_error(error: &MarkdownChunkError) -> Failure {
    match *error {
        MarkdownChunkError::LimitTooSmall {
            offset, required, ..
        } => too_small(required, offset),
        _ => Failure::usage(error.to_string()),
    }
}
