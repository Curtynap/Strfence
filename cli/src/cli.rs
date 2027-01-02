//! The terminal interface.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;

use serde_json::{json, value::RawValue};
use strfence::hygiene::{is_bidi_control, is_line_separator_control};

use crate::{
    Arg, ArgKind, Args, Command, Failure, INTERFACE, Kernel, Limits, Need, Spec, batch, check,
    commands, manifest, mcp, process,
};

const USAGE: &str = "\
Usage: strfence [--plugin PROGRAM]... [--max-input BYTES] COMMAND [OPTIONS] [FILE]

Reads FILE, or standard input if FILE is missing or is -.

Result options:
  --json    Print the whole result as JSON
  --null    End each printed piece with a NUL byte instead of a separator

Modes:
  batch     Answer one JSON request per line, for use by other programs
  mcp       Serve every command to an AI assistant over MCP
  list      List the commands; with --json, describe them in full
  check     Test every command, including plugins, against its examples
  help      Show this help, or the help for one command
  version   Show the version

--plugin runs PROGRAM with your own permissions. Use only programs you trust.
";

const INCOMPLETE: &str = "the result is incomplete; see `complete` in the command's help";
const MODES: [&str; 6] = ["batch", "check", "help", "list", "mcp", "version"];

fn is_help(word: &OsStr) -> bool {
    word == "--help" || word == "-h"
}

/// Runs the program with the built-in commands and then `plugins`.
///
/// Exits with 0 for success, 2 if the call was wrong, and 1 for any other failure.
pub fn run(plugins: Vec<Box<dyn Command>>) -> ExitCode {
    // A panic message could repeat private text, so only its place is shown.
    std::panic::set_hook(Box::new(|info| {
        let place = info.location().map(ToString::to_string).unwrap_or_default();
        // There is nowhere left to report a failure to write this.
        let _ = writeln!(io::stderr(), "strfence: a command crashed at {place}");
    }));
    let Err(stop) = start(plugins, std::env::args_os().skip(1).collect()) else {
        return ExitCode::SUCCESS;
    };
    match stop {
        Stop::Usage(message) => {
            let _ = writeln!(io::stderr(), "strfence: {message}\nTry: strfence help");
            ExitCode::from(2)
        }
        Stop::Failed(message) => {
            let _ = writeln!(io::stderr(), "strfence: {message}");
            ExitCode::FAILURE
        }
        // The reader has seen enough, as with `strfence ... | head`.
        Stop::Output(error) if error.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Stop::Output(error) => {
            let _ = writeln!(io::stderr(), "strfence: cannot write: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Why the program ends early.
pub enum Stop {
    Usage(String),
    Failed(String),
    Output(io::Error),
}

impl Stop {
    pub fn cannot_read(name: &str, error: &io::Error) -> Self {
        Self::Failed(format!("cannot read {name}: {error}"))
    }
}

impl From<Failure> for Stop {
    fn from(failure: Failure) -> Self {
        match failure.kind() {
            crate::FailureKind::Usage => Self::Usage(failure.to_string()),
            _ => Self::Failed(failure.to_string()),
        }
    }
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Self::Output(error)
    }
}

fn start(mut plugins: Vec<Box<dyn Command>>, words: Vec<OsString>) -> Result<(), Stop> {
    let mut limits = Limits::default();
    let mut max_input = None;
    let mut programs = Vec::new();
    let mut words = words.into_iter();
    let name = loop {
        let Some(word) = words.next() else {
            break None;
        };
        if is_help(&word) {
            break Some("help".into());
        }
        let Some(option) = word.to_str().and_then(|word| word.strip_prefix("--")) else {
            break Some(word);
        };
        let (option, value) = split(option);
        match option {
            "version" => break Some("version".into()),
            "plugin" | "max-input" => {
                let value = value.map(OsString::from).or_else(|| words.next());
                let value = value.ok_or_else(|| needs_value(option))?;
                if option == "plugin" {
                    programs.push(value);
                } else {
                    let bytes = value.to_str().and_then(|value| value.parse().ok());
                    limits.max_input = bytes
                        .ok_or_else(|| Stop::Usage("--max-input needs a whole number".into()))?;
                    if max_input.replace(limits.max_input).is_some() {
                        return Err(Stop::Usage("--max-input is given twice".into()));
                    }
                }
            }
            _ => return Err(Stop::Usage(format!("unknown option --{}", shown(option)))),
        }
    };
    let words: Vec<_> = words.collect();
    for program in &programs {
        plugins.extend(process::load(program, limits).map_err(Stop::Failed)?);
    }
    let mut all = commands::all();
    all.append(&mut plugins);
    let kernel = Kernel::new(all, limits).map_err(Stop::Failed)?;
    dispatch(&kernel, name.as_deref(), &words)
}

fn dispatch(kernel: &Kernel, name: Option<&OsStr>, words: &[OsString]) -> Result<(), Stop> {
    let mut stdout = io::stdout();
    let name = name.map_or("help".into(), OsStr::to_string_lossy);
    let only_json = |words: &[OsString]| match words {
        [] => Ok(false),
        [word] if word == "--json" => Ok(true),
        _ => Err(Stop::Usage(format!("{name} takes only --json"))),
    };
    let no_words = || match words {
        [] => Ok(()),
        _ => Err(Stop::Usage(format!("{name} takes no options"))),
    };
    if MODES.contains(&&*name) && matches!(words, [word] if is_help(word)) {
        stdout.write_all(overview(kernel).as_bytes())?;
        return Ok(());
    }
    match &*name {
        "help" => match words {
            [] => stdout.write_all(overview(kernel).as_bytes())?,
            [word] if MODES.iter().any(|mode| word == mode) => {
                stdout.write_all(overview(kernel).as_bytes())?;
            }
            [word] => {
                let command = find(kernel, &word.to_string_lossy())?;
                stdout.write_all(help(command.spec()).as_bytes())?;
            }
            _ => return Err(Stop::Usage("help takes one command".into())),
        },
        "version" => {
            no_words()?;
            writeln!(stdout, "strfence {}", env!("CARGO_PKG_VERSION"))?;
        }
        "list" => {
            if only_json(words)? {
                let commands: Vec<_> = kernel
                    .commands()
                    .map(|command| manifest::to_json(command.spec()))
                    .collect();
                let listed = json!({"interface": INTERFACE, "commands": commands});
                writeln!(stdout, "{listed}")?;
            } else {
                stdout.write_all(listing(kernel).as_bytes())?;
            }
        }
        "check" => {
            no_words()?;
            let problems = check(kernel);
            if !problems.is_empty() {
                return Err(Stop::Failed(problems.join("\nstrfence: ")));
            }
            writeln!(stdout, "All {} commands passed", kernel.commands().count())?;
        }
        "batch" => {
            no_words()?;
            batch::serve(kernel, io::stdin(), stdout)?;
        }
        "mcp" => {
            no_words()?;
            mcp::serve(kernel, io::stdin(), stdout)?;
        }
        _ => {
            let command = find(kernel, &name)?;
            let Some(call) = parse(command.spec(), words)? else {
                stdout.write_all(help(command.spec()).as_bytes())?;
                return Ok(());
            };
            let text = read_text(call.file, kernel.limits().max_input)?;
            let result = kernel.run(command, &text, &call.args)?;
            let shown = render(command.spec(), result, call.format)?;
            stdout.write_all(shown.as_bytes())?;
            stdout.flush()?;
        }
    }
    Ok(())
}

fn find<'a>(kernel: &'a Kernel, name: &str) -> Result<&'a dyn Command, Stop> {
    let command = kernel.find(&name.replace('-', "_"));
    command.ok_or_else(|| Stop::Usage(format!("unknown command {name:?}")))
}

fn needs_value(option: &str) -> Stop {
    Stop::Usage(format!("--{option} needs a value"))
}

/// Writes a name from outside so that it can neither control the terminal nor look like
/// another line of output.
fn shown(name: &str) -> String {
    let mut shown = String::new();
    for ch in name.chars() {
        if ch.is_control() || is_bidi_control(ch) || is_line_separator_control(ch) {
            shown.extend(ch.escape_debug());
        } else {
            shown.push(ch);
        }
    }
    shown
}

/// Splits `name=value`.
fn split(option: &str) -> (&str, Option<&str>) {
    option
        .split_once('=')
        .map_or((option, None), |(name, value)| (name, Some(value)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Plain,
    Null,
    Json,
}

struct Call<'a> {
    args: Args,
    file: Option<&'a OsStr>,
    format: Format,
}

/// Reads a command's options, or returns `None` if they ask for help.
fn parse<'a>(spec: &'static Spec, words: &'a [OsString]) -> Result<Option<Call<'a>>, Stop> {
    let mut args = Args::new(spec);
    let mut seen = Vec::new();
    let mut file = None;
    let mut format = Format::Plain;
    let mut words = words.iter();
    let mut options_ended = false;
    while let Some(word) = words.next() {
        if !options_ended && is_help(word) {
            return Ok(None);
        }
        let option = word.to_str().and_then(|word| word.strip_prefix("--"));
        let Some(option) = option.filter(|_| !options_ended) else {
            let dashed = word.as_encoded_bytes().starts_with(b"-") && word != "-";
            if dashed && !options_ended {
                let problem = match word.to_str() {
                    Some(_) => "unknown option",
                    None => "not valid UTF-8:",
                };
                return Err(Stop::Usage(format!(
                    "{problem} {word:?}; put -- before a file name that starts with -"
                )));
            }
            if file.replace(word.as_os_str()).is_some() {
                return Err(Stop::Usage("give only one file".into()));
            }
            continue;
        };
        let (name, value) = split(option);
        match (name, value) {
            ("", None) => options_ended = true,
            ("json" | "null", Some(_)) => {
                return Err(Stop::Usage(format!("--{name} takes no value")));
            }
            ("json" | "null", None) => {
                if format != Format::Plain {
                    return Err(Stop::Usage(
                        "give only one of --json and --null, and only once".into(),
                    ));
                }
                format = if name == "json" {
                    Format::Json
                } else {
                    Format::Null
                };
            }
            _ => {
                let key = name.replace('-', "_");
                let arg = spec.args.iter().find(|arg| arg.name == key);
                let arg = arg.ok_or_else(|| {
                    let command = spec.name.replace('_', "-");
                    Stop::Usage(format!("{command} has no option --{}", shown(name)))
                })?;
                if seen.contains(&arg.name) {
                    return Err(Stop::Usage(format!("--{name} is given twice")));
                }
                seen.push(arg.name);
                let value = match (arg.kind, value) {
                    (ArgKind::Flag, None) => "true",
                    (_, Some(value)) => value,
                    (_, None) => words
                        .next()
                        .ok_or_else(|| needs_value(name))?
                        .to_str()
                        .ok_or_else(|| Stop::Usage(format!("--{name} is not valid UTF-8")))?,
                };
                args.set_word(arg.name, value)?;
            }
        }
    }
    if format == Format::Null && spec.prints.is_none() {
        return Err(Stop::Usage("--null does not work with this command".into()));
    }
    let args = args.complete()?;
    Ok(Some(Call { args, file, format }))
}

fn read_text(file: Option<&OsStr>, max: usize) -> Result<String, Stop> {
    let mut bytes = Vec::new();
    let limit = (max as u64).saturating_add(1);
    let named = file.filter(|&name| name != "-");
    let read = match named {
        Some(name) => File::open(name).and_then(|file| file.take(limit).read_to_end(&mut bytes)),
        None if file.is_none() && io::stdin().is_terminal() => {
            return Err(Stop::Usage(
                "give a file, or send text to standard input".into(),
            ));
        }
        None => io::stdin().lock().take(limit).read_to_end(&mut bytes),
    };
    read.map_err(|error| {
        let name = named.map_or("standard input".into(), OsStr::to_string_lossy);
        Stop::cannot_read(&shown(&name), &error)
    })?;
    if bytes.len() > max {
        return Err(Stop::Failed(format!(
            "the text is larger than {max} bytes; to allow more, put --max-input BYTES before \
             the command"
        )));
    }
    String::from_utf8(bytes).map_err(|error| {
        let offset = error.utf8_error().valid_up_to();
        Stop::Failed(format!("the text is not valid UTF-8 at byte {offset}"))
    })
}

/// A record of a result, whose values are not built yet. Building a whole result at once
/// could take 90 times the memory of its JSON.
type Record<'a> = BTreeMap<&'a str, &'a RawValue>;

/// Turns a result into what the terminal shows.
fn render(spec: &Spec, mut json: String, format: Format) -> Result<String, Stop> {
    if format == Format::Json {
        json.push('\n');
        return Ok(json);
    }
    let broken = |_| Failure::internal();
    let mut result: Record = serde_json::from_str(&json).map_err(broken)?;
    let items: Vec<&RawValue> = match spec.list.and_then(|list| result.remove(list.name)) {
        Some(items) => serde_json::from_str(items.get()).map_err(broken)?,
        None => Vec::new(),
    };
    if result.get("complete").map(|flag| flag.get()) == Some("false") {
        // There is nowhere left to report a failure to write this.
        let _ = writeln!(io::stderr(), "strfence: {INCOMPLETE}");
    }
    let mut out = String::new();
    let Some(printed) = spec.prints else {
        for item in items {
            let item: Record = serde_json::from_str(item.get()).map_err(broken)?;
            let fields = spec.list.map_or(&[][..], |list| list.fields);
            let values: Vec<_> = fields.iter().map(|field| plain(item[field.name])).collect();
            let _ = writeln!(out, "{}", values.join("\t"));
        }
        for field in spec.fields {
            let _ = writeln!(out, "{}: {}", field.name, plain(result[field.name]));
        }
        return Ok(out);
    };
    let refuse_nul = |text: &str| {
        if text.contains('\0') {
            return Err(Stop::Failed(
                "the result contains a NUL byte itself; use --json instead of --null".into(),
            ));
        }
        Ok(())
    };
    if spec.list.is_none() {
        let mut text = plain(result[printed]);
        if format == Format::Null {
            refuse_nul(&text)?;
            text.push('\0');
        } else if !text.ends_with('\n') && io::stdout().is_terminal() {
            text.push('\n');
        }
        return Ok(text);
    }
    for (index, item) in items.into_iter().enumerate() {
        let item: Record = serde_json::from_str(item.get()).map_err(broken)?;
        let text = plain(item[printed]);
        if format == Format::Null {
            refuse_nul(&text)?;
            out.push_str(&text);
            out.push('\0');
            continue;
        }
        if index > 0 {
            out.push_str("---\n");
        }
        out.push_str(&text);
        if !text.ends_with('\n') {
            out.push('\n');
        }
    }
    Ok(out)
}

fn plain(value: &RawValue) -> String {
    match value.get() {
        "null" => "-".into(),
        // Anything but a text looks the same in JSON.
        json => serde_json::from_str(json).unwrap_or_else(|_| json.into()),
    }
}

fn listing(kernel: &Kernel) -> String {
    let mut text = String::new();
    for command in kernel.commands() {
        let spec = command.spec();
        // Writing to a `String` does not fail, here and below.
        let _ = writeln!(
            text,
            "  {:<14} {}",
            spec.name.replace('_', "-"),
            spec.summary
        );
    }
    text
}

fn overview(kernel: &Kernel) -> String {
    format!("{USAGE}\nCommands:\n{}", listing(kernel))
}

fn help(spec: &Spec) -> String {
    let name = spec.name.replace('_', "-");
    let mut text = format!(
        "{}\n\nUsage: strfence {name} [OPTIONS] [FILE]\n\n{}\n\nOptions:\n",
        spec.summary,
        wrap(spec.description)
    );
    for arg in spec.args {
        let _ = writeln!(text, "  {}\n      {}", option(arg), arg.help);
    }
    text.push_str("  --json\n      Print the whole result as JSON.\n");
    if spec.prints.is_some() {
        text.push_str("  --null\n      End each printed piece with a NUL byte.\n");
    }
    text.push_str("\nJSON result:\n");
    if let Some(list) = spec.list {
        let _ = writeln!(text, "  {}: {}", list.name, list.help);
        for field in list.fields {
            let _ = writeln!(text, "    {}: {}", field.name, field.help);
        }
    }
    for field in spec.fields {
        let _ = writeln!(text, "  {}: {}", field.name, field.help);
    }
    text
}

/// Breaks a paragraph into lines of at most 80 characters.
fn wrap(text: &str) -> String {
    let mut wrapped = String::new();
    let mut width = 0;
    for word in text.split_whitespace() {
        let len = word.chars().count();
        if width > 0 {
            let fits = width + 1 + len <= 80;
            wrapped.push(if fits { ' ' } else { '\n' });
            width = if fits { width + 1 } else { 0 };
        }
        wrapped.push_str(word);
        width += len;
    }
    wrapped
}

fn option(arg: &Arg) -> String {
    let name = arg.name.replace('_', "-");
    let value = match arg.kind {
        ArgKind::Flag => return format!("--{name}"),
        ArgKind::Count { .. } => "NUMBER".into(),
        ArgKind::Text { .. } => "TEXT".into(),
        ArgKind::Choice(words) => words.join("|"),
    };
    let note = match arg.need {
        Need::Required => "  (required)".into(),
        Need::Optional | Need::DefaultText("") => String::new(),
        Need::DefaultCount(value) => format!("  (default {value})"),
        Need::DefaultText(value) => format!("  (default {})", shown(value)),
    };
    format!("--{name} {value}{note}")
}
