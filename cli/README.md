# strfence command line, MCP server and plugins

One small program, `strfence`, makes the crate's text tools available to people in a
terminal, to other software, and to AI assistants. It works only on the text it is given.
The built-in commands read no other files and use no network.

| Command | What it does |
| --- | --- |
| `clamp` | Shorten text to fit a limit in bytes, characters or UTF-16 units |
| `chunk` | Split text into pieces that each fit, losing nothing |
| `code-blocks` | List the fenced code blocks in Markdown, with their languages |
| `measure` | Measure text in every unit that a size limit might use |
| `inspect` | Find characters that are invisible, reorder text or control a terminal |

Build it with `cargo build --release --manifest-path cli/Cargo.toml`. The program is then at
`cli/target/release/strfence`.

## In a terminal

```sh
strfence clamp --max-bytes 200 --break-at word --suffix … notes.txt
strfence chunk --max-bytes 2000 --markdown README.md
strfence code-blocks --language python,py README.md
strfence help clamp
```

Add `--json` for the whole result. Add `--null` to end each piece with a NUL byte, which
keeps pieces exact in scripts. Text that contains a NUL byte itself needs `--json`. Exit
codes are 0 for success, 2 for a wrong call and 1 for any other failure.

No character is ever cut in half. A flag, a joined emoji or a letter with a separate accent
is several characters, though, so `clamp` and `chunk` can cut between them.

## With an AI assistant

`strfence mcp` is a Model Context Protocol server over standard input and output. Most
assistants accept this configuration:

```json
{
  "mcpServers": {
    "strfence": { "command": "/path/to/strfence", "args": ["mcp"] }
  }
}
```

It supports protocol versions 2026-07-28, 2025-11-25 and 2025-06-18. Every command is one
tool, with `strfence_` in front of its name. A mistake in a call is returned to the model
with what to change.

## From other software

`strfence batch` keeps running and answers one JSON request per line, in order, so a
program in any language pays for starting it only once. An `id` is text or a whole number
of at most 64 bits:

```json
{"id": 1, "command": "clamp", "text": "café!", "args": {"max_bytes": 4}}
{"id":1,"ok":true,"result":{"text":"caf","truncated":true,"original_bytes":6}}
{"id": 2, "command": "clamp", "text": "café!"}
{"id":2,"ok":false,"error":{"kind":"usage","message":"give exactly one of max_bytes, max_chars and max_utf16"}}
```

A bad request does not stop the others. Its `id` is null if it could not be read. The
`kind` of an error is one of these:

| Kind | Meaning |
| --- | --- |
| `usage` | The request is wrong, and the message says what to change |
| `limit` | The text or the result is too large |
| `contract` | A plugin broke one of the rules below |
| `internal` | A command crashed, or a plugin program stopped or took too long |

`strfence list --json` describes every command in full. Rust, C and Python programs should
call the library instead, which is much faster. Only Rust has `code-blocks` there so far
(`markdown_segments`).

## Plugins

A plugin adds commands. They appear in the terminal, in `batch` and as MCP tools, with
generated help and schemas. Built-in commands use the same interface.

| | Rust | Any language |
| --- | --- | --- |
| How | Implement `Command`, pass it to `strfence_cli::run` | Answer JSON lines, start with `--plugin PROGRAM` |
| Speed | Compiled in | One round trip between processes per call |
| Example | [`examples/shout.rs`](examples/shout.rs) | [`examples/shout.py`](examples/shout.py) |

### The rules

A plugin that breaks a rule is refused, and a partial or wrong result never reaches the
caller.

1. **Describe everything.** Each command declares its name, help, arguments, result fields
   and at least one example with its exact result. Names are 1 to 32 lowercase letters,
   digits or `_`. Names that are taken or reserved are refused.
2. **Arguments are checked first.** The plugin sees only values that fit its description.
3. **Results are checked too.** They must have exactly the declared fields, in order and of
   the declared type.
4. **Same input, same result.** A command depends only on its text and arguments.
5. **Sizes are limited.** Text may have 16 MiB (`--max-input` changes this) and a result
   64 MiB. A plugin program has 10 seconds for each answer.
6. **Failures stay contained.** A crash ends that call only. A plugin program that stops,
   hangs or answers the wrong request is not used again until the next start.

The kernel enforces 1, 2, 3, 5 and 6. Rule 4 cannot be proven, but `strfence check` runs
every example twice, with its own text and with awkward text, and compares the results:

```sh
strfence --plugin ./shout.py check
```

Plugins are not sandboxed. A plugin runs with your permissions, so use only ones that you
trust. Programs are never looked for or loaded unless `--plugin` names them.

Plugins in Rust are part of the program, so an endless loop or a stack overflow in one
stops everything. In Rust, write no output except through `Output` and `eprintln!`.

### Messages for a plugin program

Read one line, write exactly one line, and repeat until the input ends. Write nothing before
a request, and write messages for people to standard error.

```text
-> {"interface":1,"id":0,"describe":true}
<- {"id":0,"interface":1,"commands":[...]}
-> {"id":1,"command":"shout","text":"hi","args":{"times":1}}
<- {"id":1,"result":{"text":"HI"}}
<- {"id":1,"error":"what the caller should change"}
```

The last line is the other possible answer. An error is one line of at most 1000 bytes.
`args` always has every flag and every argument with a default. An optional argument that
was not given is left out. Ignore keys in a request that you do not know, because later
versions may add some. All text must be whole Unicode characters.

A command's description has these keys, and no others:

| Key | Value |
| --- | --- |
| `name`, `summary`, `description` | Text. The summary is one line of at most 100 characters |
| `args` | List of arguments, which can be empty |
| `list` | Optional: `name`, `help` and `fields` of a repeated part of the result |
| `fields` | The rest of the result. It can be empty only if there is a `list` |
| `prints` | Optional: the text field that the terminal shows |
| `examples` | At least one: `text`, `args` and the exact `result` |

An argument has `name`, `help`, `type`, and either `"required": true`, a `default` or
neither. Its type is `flag`, `count` with `min` and `max`, `text` with `max_bytes`, or
`choice` with `choices`. A field has `name`, `help`, `type` (`text`, `count` or `flag`) and
`"optional": true` if it can be null. `strfence list --json` shows the built-in commands in
this form.

`--plugin` takes the path of a program, without arguments. If that is a shell script, it
must start the real program with `exec`, or a hung program cannot be stopped.

## Is it easy for an AI to use?

[`evals/strfence.xml`](evals/strfence.xml) has ten questions with exact answers for testing
that, in the format of Anthropic's MCP evaluation guide.
